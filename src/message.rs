use regex::Regex;
use std::sync::LazyLock;

static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
static BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<br\s*/?>").unwrap());
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s一-龟<>"']+"#).unwrap());

#[derive(Default)]
pub(crate) struct Message {
    pub kind: &'static str,
    pub text: String,
    pub url: String,
    pub quoted: String,
    pub title: String,
    pub md5: String,
}

fn strip_tags(input: &str) -> String {
    let breaks = BREAKS.replace_all(input, "\n");
    let text = TAGS.replace_all(&breaks, "");
    html_escape::decode_html_entities(&text).trim().to_owned()
}

fn node_text(node: Option<roxmltree::Node<'_, '_>>) -> String {
    node.and_then(|node| node.text())
        .map(|s| html_escape::decode_html_entities(s.trim()).into_owned())
        .unwrap_or_default()
}

fn after_open_tag<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    input.match_indices(&open).find_map(|(start, _)| {
        let rest = &input[start + open.len()..];
        if !rest.starts_with(|c: char| c == '>' || c.is_whitespace()) {
            return None;
        }
        Some(rest.split_once('>')?.1)
    })
}

fn raw_field<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let close = format!("</{tag}>");
    Some(after_open_tag(input, tag)?.split_once(&close)?.0)
}

fn field(input: &str, doc: Option<&roxmltree::Document<'_>>, tag: &str) -> String {
    if let Some(doc) = doc {
        return node_text(
            doc.root_element()
                .descendants()
                .skip(1)
                .find(|node| node.has_tag_name(tag)),
        );
    }
    raw_field(input, tag)
        .map(|text| strip_tags(&text.replace("<![CDATA[", "").replace("]]>", "")))
        .unwrap_or_default()
}

fn child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    tag: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    parent.children().find(|node| node.has_tag_name(tag))
}

fn app_message<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> Option<roxmltree::Node<'a, 'input>> {
    let root = doc.root_element();
    if root.has_tag_name("appmsg") {
        Some(root)
    } else {
        child(root, "appmsg")
    }
}

fn quoted_app_title(input: &str) -> Option<String> {
    if let Ok(doc) = roxmltree::Document::parse(input) {
        return app_message(&doc).map(|app| node_text(child(app, "title")));
    }
    // Some snapshots have a partial wrapper but retain a complete app title.
    let app = after_open_tag(input, "appmsg")?;
    let app = app.split_once("</appmsg>").map_or(app, |(app, _)| app);
    Some(field(app, None, "title"))
}

fn reference_text(refer_type: &str, content: &str) -> String {
    if refer_type == "49" {
        // Parse the embedded XML before decoding entities belonging to its fields.
        let title = quoted_app_title(content).or_else(|| {
            let decoded = html_escape::decode_html_entities(content);
            quoted_app_title(&decoded)
        });
        return match title {
            Some(title) if !title.is_empty() => title,
            Some(_) => "[应用消息]".into(),
            None if content.is_empty() => "[应用消息]".into(),
            None => html_escape::decode_html_entities(content).into_owned(),
        };
    }
    let label = match refer_type {
        "3" => "[图片]",
        "34" => "[语音]",
        "42" => "[名片]",
        "43" => "[视频]",
        "47" => "[表情]",
        "48" => "[位置]",
        "66" => "[消息类型 66]",
        _ => return html_escape::decode_html_entities(content).into_owned(),
    };
    label.into()
}

fn quote_fields(input: &str, doc: Option<&roxmltree::Document<'_>>) -> (String, String) {
    let app = doc.and_then(app_message);
    let (title, name, content, refer_type) = if let Some(app) = app {
        let refer = child(app, "refermsg");
        (
            node_text(child(app, "title")),
            node_text(refer.and_then(|node| child(node, "displayname"))),
            refer
                .and_then(|node| child(node, "content"))
                .and_then(|node| node.text())
                .unwrap_or_default()
                .trim()
                .to_owned(),
            node_text(refer.and_then(|node| child(node, "type"))),
        )
    } else {
        let app = raw_field(input, "appmsg").unwrap_or(input);
        let refer = raw_field(app, "refermsg").unwrap_or_default();
        (
            field(app, None, "title"),
            field(refer, None, "displayname"),
            field(refer, None, "content"),
            field(refer, None, "type"),
        )
    };
    let content = reference_text(&refer_type, &content);
    let quoted = match (name.is_empty(), content.is_empty()) {
        (true, _) => content,
        (_, true) => name,
        _ => format!("{name}: {content}"),
    };
    (title, quoted)
}

fn attr(input: &str, doc: Option<&roxmltree::Document<'_>>, tag: &str, attr: &str) -> String {
    if let Some(doc) = doc {
        return doc
            .root_element()
            .descendants()
            .find(|node| node.has_tag_name(tag))
            .and_then(|node| node.attribute(attr))
            .unwrap_or_default()
            .to_owned();
    }
    let open = format!("<{tag}");
    let attr = format!("{attr}=\"");
    input
        .match_indices(&open)
        .find_map(|(start, _)| {
            let rest = &input[start + open.len()..];
            if !rest.starts_with(|c: char| c == '>' || c.is_whitespace()) {
                return None;
            }
            let (header, _) = rest.split_once('>')?;
            let (_, value) = header.split_once(&attr)?;
            Some(value.split_once('"')?.0.to_owned())
        })
        .unwrap_or_default()
}

pub(crate) fn parse(local_type: i64, input: &str) -> Message {
    let kind = local_type as u32;
    let xml = if matches!(kind, 1 | 3 | 34 | 42 | 43 | 47 | 48 | 49) && input.contains('<') {
        // Group app messages can start with a sender line before the XML.
        let body = if kind == 49 {
            input
                .split_once(":\n")
                .filter(|(sender, _)| !sender.contains('<'))
                .map_or(input, |(_, body)| body)
        } else {
            input
        };
        roxmltree::Document::parse(body).ok()
    } else {
        None
    };
    let field = |tag| field(input, xml.as_ref(), tag);
    let attr = |tag, name| attr(input, xml.as_ref(), tag, name);
    let mut m = Message::default();
    (m.kind, m.text) = match kind {
        1 => {
            let text = strip_tags(input);
            m.url = URL
                .find(&text)
                .map(|s| {
                    s.as_str()
                        .trim_end_matches(&[')', '.', ',', ';', '，', '。', '；', '）', '】'][..])
                        .to_owned()
                })
                .unwrap_or_default();
            m.quoted = field("refermsg");
            if text.is_empty() && !m.quoted.is_empty() {
                ("quote", m.quoted.clone())
            } else {
                ("text", text)
            }
        }
        3 => {
            m.md5 = attr("img", "md5");
            (
                "image",
                if m.md5.is_empty() {
                    "[图片]（无 md5）"
                } else {
                    "[图片]"
                }
                .into(),
            )
        }
        34 => {
            let ms: i64 = attr("voicemsg", "voicelength").parse().unwrap_or(0);
            (
                "voice",
                format!("[语音 {}″]", (ms as f64 / 1000.0).round_ties_even() as i64),
            )
        }
        42 => ("card", format!("[名片] {}", attr("msg", "nickname"))),
        43 => {
            m.md5 = attr("videomsg", "md5");
            ("video", "[视频]".into())
        }
        47 => {
            m.md5 = attr("emoji", "md5");
            ("emoji", "[表情]".into())
        }
        48 => (
            "location",
            format!("[位置] {} {}", field("label"), field("poiname")),
        ),
        49 => {
            m.title = field("title");
            let description = field("des");
            let subtype = xml
                .as_ref()
                .and_then(app_message)
                .map_or_else(|| field("type"), |app| node_text(child(app, "type")));
            match subtype.as_str() {
                "6" => ("file", format!("[文件] {}", m.title)),
                "5" => {
                    m.url = field("url");
                    (
                        "link",
                        if description.is_empty() {
                            format!("[链接] {}", m.title)
                        } else {
                            format!("[链接] {}\n{description}", m.title)
                        },
                    )
                }
                "57" => {
                    let (title, quoted) = quote_fields(input, xml.as_ref());
                    m.title.clone_from(&title);
                    m.quoted = quoted;
                    ("quote", title)
                }
                "33" | "36" | "51" | "3" => {
                    m.url = field("url");
                    ("app", format!("[小程序/应用] {}", m.title))
                }
                "2001" => ("app", format!("[红包] {}", m.title)),
                _ => {
                    m.url = field("url");
                    (
                        "app",
                        format!("[卡片 type={subtype}] {} {description}", m.title),
                    )
                }
            }
        }
        10000 => ("system", strip_tags(input).chars().take(500).collect()),
        _ => {
            let text = strip_tags(input);
            (
                "other",
                if text.is_empty() {
                    format!("[type={kind}]")
                } else {
                    text.chars().take(300).collect()
                },
            )
        }
    };
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_plain_text_and_link_cards() {
        let text = parse(1, "看<br/>https://example.org/a。");
        assert_eq!(text.text, "看\nhttps://example.org/a。");
        assert_eq!(text.url, "https://example.org/a");
        let card = parse((6_i64 << 32) + 49, "<msg><appmsg><type>5</type><title><![CDATA[A]]></title><des>B</des><url>https://example.org</url></appmsg></msg>");
        assert_eq!((card.kind, card.text.as_str()), ("link", "[链接] A\nB"));
    }

    #[test]
    fn quote_does_not_substitute_description_or_nested_fields() {
        let msg = parse(
            49,
            "<msg><appmsg><type>57</type><des>摘要</des><refermsg>\
             <msgsource><displayname>元数据</displayname><title>旧标题</title></msgsource>\
             <content>原文 &amp; 更多</content></refermsg></appmsg></msg>",
        );
        assert_eq!((msg.kind, msg.text.as_str()), ("quote", ""));
        assert_eq!(msg.quoted, "原文 & 更多");

        let msg = parse(
            49,
            "<msg><appmsg><type>57</type><title>回复</title><des>摘要</des></appmsg></msg>",
        );
        assert_eq!((msg.text.as_str(), msg.quoted.as_str()), ("回复", ""));
    }

    #[test]
    fn quote_extracts_separate_fields_when_xml_is_malformed() {
        let msg = parse(
            49,
            "<msg><appmsg><type>57</type><title>回复 & 说明</title><refermsg>\
             <displayname>小明</displayname><content>原文</content>\
             <msgsource>元数据</msgsource></refermsg></appmsg></msg>",
        );
        assert_eq!(
            (msg.text.as_str(), msg.quoted.as_str()),
            ("回复 & 说明", "小明: 原文")
        );
    }

    #[test]
    fn quote_shows_the_title_of_a_referenced_reply_instead_of_its_xml() {
        let msg = parse(
            49,
            "<msg><appmsg><title>这次的回复</title><type>57</type><refermsg>\
             <type>49</type><displayname>小明</displayname>\
             <content>&lt;msg&gt;&lt;appmsg&gt;&lt;title&gt;上一条回复&lt;/title&gt;\
             &lt;type&gt;57&lt;/type&gt;&lt;appattach/&gt;&lt;/appmsg&gt;&lt;/msg&gt;</content>\
             <msgsource>元数据</msgsource></refermsg></appmsg></msg>",
        );
        assert_eq!((msg.kind, msg.text.as_str()), ("quote", "这次的回复"));
        assert_eq!(msg.quoted, "小明: 上一条回复");
    }

    #[test]
    fn group_quote_uses_outer_type_when_refermsg_comes_first() {
        let msg = parse(
            49,
            "group_sender:\n<msg><appmsg><title>回复</title><refermsg>\
             <type>3</type><content>&lt;img/&gt;</content>\
             </refermsg><type>57</type></appmsg></msg>",
        );
        assert_eq!((msg.kind, msg.text.as_str()), ("quote", "回复"));
        assert_eq!(msg.quoted, "[图片]");
    }

    #[test]
    fn quote_uses_labels_for_non_text_references_without_hiding_plain_text() {
        for (refer_type, expected) in [
            (3, "[图片]"),
            (34, "[语音]"),
            (42, "[名片]"),
            (43, "[视频]"),
            (47, "[表情]"),
            (48, "[位置]"),
            (66, "[消息类型 66]"),
        ] {
            let msg = parse(
                49,
                &format!(
                    "<msg><appmsg><title>回复</title><type>57</type><refermsg>\
                     <type>{refer_type}</type><displayname>小明</displayname>\
                     <content><![CDATA[<msg private='metadata'>]]></content>\
                     </refermsg></appmsg></msg>"
                ),
            );
            assert_eq!(msg.quoted, format!("小明: {expected}"));
        }
        let msg = parse(
            49,
            "<msg><appmsg><title>回复</title><type>57</type><refermsg>\
             <type>1</type><content>&lt;msg&gt;这是文字&lt;/msg&gt; &amp; 更多</content>\
             </refermsg></appmsg></msg>",
        );
        assert_eq!(msg.quoted, "<msg>这是文字</msg> & 更多");
    }

    #[test]
    fn quote_recovers_app_titles_from_escaped_or_partial_xml() {
        for (content, expected) in [
            (
                "<msg><appmsg><title>A &lt; B &amp; C</title></appmsg></msg>",
                "A < B & C",
            ),
            ("prefix <msg><appmsg><title>保留标题</title>", "保留标题"),
            ("<msg><appmsg><title/></appmsg></msg>", "[应用消息]"),
            ("微信里的普通描述", "微信里的普通描述"),
        ] {
            let msg = parse(
                49,
                &format!(
                    "<msg><appmsg><title>回复</title><type>57</type><refermsg>\
                     <type>49</type><content><![CDATA[{content}]]></content>\
                     </refermsg></appmsg></msg>"
                ),
            );
            assert_eq!(msg.quoted, expected);
        }
    }
}
