use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use rusqlite::{Connection, Row};
use serde::Serialize;
use serde_json::json;
use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) struct Pending(Vec<(NamedTempFile, PathBuf)>);

impl Pending {
    fn stage(
        &mut self,
        path: PathBuf,
        write: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<()> {
        let mut file = NamedTempFile::new_in(path.parent().context("输出缺少父目录")?)?;
        {
            let mut writer = BufWriter::new(file.as_file_mut());
            write(&mut writer)?;
            writer.flush()?;
        }
        self.0.push((file, path));
        Ok(())
    }

    pub(crate) fn publish(self) -> Result<()> {
        for (temp, path) in self.0 {
            temp.persist(&path)
                .with_context(|| format!("无法替换 {}", path.display()))?;
        }
        Ok(())
    }
}

pub(crate) fn timestamp(ts: i64, format: &str) -> Result<String> {
    let time = DateTime::from_timestamp(ts, 0).context("消息包含超出范围的时间戳")?;
    Ok(time.with_timezone(&Local).format(format).to_string())
}

#[derive(Serialize)]
struct Session {
    talker: String,
    name: String,
    msg_count: i64,
    first_ts: i64,
    last_ts: i64,
}

fn sessions(db: &Connection) -> Result<Vec<Session>> {
    let mut query = db.prepare(
        "select talker,name,msg_count,first_ts,last_ts from sessions order by last_ts desc,talker",
    )?;
    let rows = query.query_map([], |r| {
        Ok(Session {
            talker: r.get(0)?,
            name: r.get(1)?,
            msg_count: r.get(2)?,
            first_ts: r.get(3)?,
            last_ts: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn text(row: &Row<'_>, index: usize) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>(index)?.unwrap_or_default())
}

fn jsonl(db: &Connection, out: &mut dyn Write) -> Result<()> {
    let mut query = db.prepare(
        "select uid,talker,talker_name,sender,sender_name,is_self,ts,kind,text,url,quoted,media_path
         from messages order by ts",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let ts: i64 = row.get(6)?;
        serde_json::to_writer(
            &mut *out,
            &json!({
                "uid": text(row,0)?, "talker": text(row,1)?, "talker_name": text(row,2)?,
                "sender": text(row,3)?, "sender_name": text(row,4)?, "is_self": row.get::<_,bool>(5)?,
                "time": timestamp(ts, "%Y-%m-%d %H:%M:%S")?, "ts": ts, "kind": text(row,7)?,
                "text": text(row,8)?, "url": text(row,9)?, "quoted": text(row,10)?, "media": text(row,11)?
            }),
        )?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn markdown(db: &Connection, sessions: &[Session], out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "# 微信聊天归档\n\n导出时间：{}\n",
        Local::now().format("%Y-%m-%dT%H:%M:%S")
    )?;
    let mut query = db.prepare("select ts,sender_name,is_self,text,url,media_path from messages where talker=? order by ts")?;
    for session in sessions {
        let name = if session.name.is_empty() {
            &session.talker
        } else {
            &session.name
        };
        writeln!(out, "\n## {name}（{} 条）\n", session.msg_count)?;
        writeln!(
            out,
            "时间范围：{} ~ {}",
            timestamp(session.first_ts, "%Y-%m-%d")?,
            timestamp(session.last_ts, "%Y-%m-%d")?
        )?;
        let mut day = String::new();
        let mut rows = query.query([&session.talker])?;
        while let Some(row) = rows.next()? {
            let ts = row.get(0)?;
            let date = timestamp(ts, "%Y-%m-%d")?;
            if date != day {
                day = date;
                writeln!(out, "\n### {day}\n")?;
            }
            let sender_name = text(row, 1)?;
            let sender = if row.get(2)? {
                "我"
            } else if sender_name.is_empty() {
                "对方"
            } else {
                &sender_name
            };
            let content = text(row, 3)?;
            let url = text(row, 4)?;
            let media = text(row, 5)?;
            write!(
                out,
                "- `{}` **{sender}**：{}",
                timestamp(ts, "%H:%M")?,
                content.replace('\n', " ")
            )?;
            if !url.is_empty() && !content.contains(&url) {
                write!(out, " <{url}>")?;
            }
            if !media.is_empty() {
                write!(out, " → `{media}`")?;
            }
            writeln!(out)?;
        }
    }
    Ok(())
}

fn html(
    db: &Connection,
    sessions: &[Session],
    template: &str,
    limit: usize,
    out: &mut dyn Write,
) -> Result<()> {
    let mut query = db.prepare(
        "select m.uid,m.talker,m.talker_name,m.sender_name,m.is_self,m.ts,m.kind,m.text,m.url,m.media_path,a.status,m.quoted
         from messages m left join media a on a.id=m.uid
         order by m.ts desc limit ?",
    )?;
    let mut rows = query.query([i64::try_from(limit)?])?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next()? {
        let ts = row.get(5)?;
        messages.push(json!({
            "uid": text(row,0)?, "talker": text(row,1)?, "talker_name": text(row,2)?,
            "sender_name": text(row,3)?, "is_self": row.get::<_,i64>(4)?, "ts": ts,
            "kind": text(row,6)?, "text": text(row,7)?, "url": text(row,8)?,
            "media_path": text(row,9)?, "media_status": text(row,10)?, "quoted": text(row,11)?,
            "time": timestamp(ts,"%Y-%m-%d %H:%M")?
        }));
    }
    messages.reverse();
    let payload = json!({
        "sessions": sessions, "messages": messages, "generated": Local::now().format("%Y-%m-%d %H:%M").to_string(),
    });
    let (before, after) = template
        .split_once("__DATA__")
        .context("网页模板没有数据占位符")?;
    out.write_all(before.as_bytes())?;
    out.write_all(payload.to_string().replace("</", "<\\/").as_bytes())?;
    out.write_all(after.as_bytes())?;
    Ok(())
}

pub(crate) fn generate(
    db: &Connection,
    out: &Path,
    template: &str,
    limit: usize,
) -> Result<Pending> {
    let sessions = sessions(db)?;
    let mut files = Pending(Vec::new());
    files.stage(out.join("export.jsonl"), |writer| jsonl(db, writer))?;
    files.stage(out.join("chats.md"), |writer| {
        markdown(db, &sessions, writer)
    })?;
    files.stage(out.join("index.html"), |writer| {
        html(db, &sessions, template, limit, writer)
    })?;
    Ok(files)
}
