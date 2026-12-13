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

fn field(input: &str, doc: Option<&roxmltree::Document<'_>>, tag: &str) -> String {
    if let Some(doc) = doc {
        return doc
            .root_element()
            .descendants()
            .skip(1)
            .find(|node| node.has_tag_name(tag))
            .and_then(|node| node.text())
            .map(|s| html_escape::decode_html_entities(s.trim()).into_owned())
            .unwrap_or_default();
    }
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    input
        .match_indices(&open)
        .find_map(|(start, _)| {
            let rest = &input[start + open.len()..];
            if !rest.starts_with(|c: char| c == '>' || c.is_whitespace()) {
                return None;
            }
            let (_, text) = rest.split_once('>')?;
            let (text, _) = text.split_once(&close)?;
            Some(strip_tags(
                &text.replace("<![CDATA[", "").replace("]]>", ""),
            ))
        })
        .unwrap_or_default()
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
        roxmltree::Document::parse(input).ok()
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
            let subtype = field("type");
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
                    m.quoted = field("refermsg");
                    if m.quoted.is_empty() {
                        m.quoted = description;
                    }
                    (
                        "quote",
                        format!(
                            "[引用] {}",
                            if m.quoted.is_empty() {
                                &m.title
                            } else {
                                &m.quoted
                            }
                        ),
                    )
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
}
