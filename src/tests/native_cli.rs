use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

const TABLE: &str = "Msg_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    account: PathBuf,
    workdir: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let account = home.join(
            "Library/Containers/com.tencent.xinWeChat/Data/Documents/xwechat_files/custom_account_1a2b",
        );
        fs::create_dir_all(account.join("db_storage"))?;
        let workdir = temp.path().join("archive");
        Ok(Self {
            _temp: temp,
            home,
            account,
            workdir,
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wxarchive"));
        command
            .env("HOME", &self.home)
            .env("PATH", "")
            .env("WXARCHIVE_DIR", &self.workdir);
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command().args(args).output()?;
        ensure!(
            status.success(),
            "{args:?}: {status}; {}",
            String::from_utf8_lossy(&stderr)
        );
        Ok(String::from_utf8(stdout)?)
    }

    fn shard(&self, number: u32, sender: &str, rows: &[(i64, i64, i64, &str)]) -> Result<()> {
        let dir = self.workdir.join("decrypted/message");
        fs::create_dir_all(&dir)?;
        let db = Connection::open(dir.join(format!("message_{number}.db")))?;
        db.execute_batch(&format!(
            "create table Name2Id(user_name);
             create table {TABLE}(local_id,local_type,create_time,message_content,
                                packed_info_data,WCDB_CT_message_content,real_sender_id);"
        ))?;
        db.execute("insert into Name2Id values(?)", [sender])?;
        let mut insert = db.prepare(&format!("insert into {TABLE} values(?,?,?,?,null,0,1)"))?;
        for &(id, kind, timestamp, body) in rows {
            insert.execute(params![id, kind, timestamp, body])?;
        }
        Ok(())
    }

    fn jsonl(&self) -> Result<Vec<Value>> {
        let text = fs::read_to_string(self.workdir.join("export.jsonl"))?;
        Ok(text
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?)
    }
}

#[test]
fn export_keeps_colliding_message_ids_and_is_idempotent() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.shard(
        0,
        "custom_account",
        &[(1, 1, 1_700_000_000, "独立入口测试")],
    )?;
    fixture.shard(1, "historical_sender", &[(1, 1, 1_699_999_999, "历史分片")])?;
    let dir = fixture.workdir.to_str().context("test path is not UTF-8")?;
    fixture.run(&["export", "--workdir", dir, "--jobs", "2"])?;

    let rows = fixture.jsonl()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["text"], "历史分片");
    assert_eq!(rows[0]["sender"], "historical_sender");
    assert_eq!(rows[1]["text"], "独立入口测试");
    assert_ne!(rows[0]["uid"], rows[1]["uid"]);
    assert!(fixture.run(&["list"])?.contains("2 条"));
    for query in ["入口测试", "入口"] {
        assert!(fixture.run(&["search", query])?.contains("独立入口测试"));
    }
    for file in ["chats.md", "index.html"] {
        assert!(fs::read_to_string(fixture.workdir.join(file))?.contains("独立入口测试"));
    }

    fixture.run(&["export", "--jobs", "1"])?;
    assert_eq!(fixture.jsonl()?, rows);
    Ok(())
}

#[test]
fn export_separates_quote_reply_from_referenced_message() -> Result<()> {
    let fixture = Fixture::new()?;
    let body = "group_sender:\n<msg><appmsg><title>回覆正文</title><type>57</type><refermsg>\
                <displayname>小明</displayname><content><![CDATA[引用原文\n第二行]]></content>\
                <msgsource>&lt;msgsource&gt;内部元数据&lt;/msgsource&gt;</msgsource>\
                </refermsg></appmsg></msg>";
    fixture.shard(
        0,
        "group_sender",
        &[(1, (57_i64 << 32) + 49, 1_700_000_000, body)],
    )?;
    fixture.run(&["export", "--jobs", "1"])?;

    let rows = fixture.jsonl()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "quote");
    assert_eq!(rows[0]["text"], "回覆正文");
    assert_eq!(rows[0]["quoted"], "小明: 引用原文\n第二行");
    assert!(fixture.run(&["search", "回覆正文"])?.contains("回覆正文"));
    let html = fs::read_to_string(fixture.workdir.join("index.html"))?;
    let payload = html
        .split_once("<script id=\"payload\" type=\"application/json\">")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .context("viewer payload not found")?
        .0;
    let data: Value = serde_json::from_str(payload)?;
    assert_eq!(data["messages"][0]["text"], rows[0]["text"]);
    assert_eq!(data["messages"][0]["quoted"], rows[0]["quoted"]);
    Ok(())
}

#[test]
fn media_limit_copies_at_the_boundary_and_records_the_oversized_source() -> Result<()> {
    const LIMIT: u64 = 1024 * 1024;
    let fixture = Fixture::new()?;
    let files = fixture.account.join("msg/file");
    fs::create_dir_all(&files)?;
    fs::File::create(files.join("at-limit.zip"))?.set_len(LIMIT)?;
    let oversized = files.join("oversized.zip");
    fs::File::create(&oversized)?.set_len(LIMIT + 1)?;
    let file_message =
        |name| format!("<msg><appmsg><type>6</type><title>{name}</title></appmsg></msg>");
    fixture.shard(
        0,
        "custom_account",
        &[
            (1, 49, 1_700_000_000, &file_message("at-limit.zip")),
            (2, 49, 1_700_000_001, &file_message("oversized.zip")),
        ],
    )?;
    fixture.run(&["export", "--max-media-mb", "1"])?;

    let db = Connection::open(fixture.workdir.join("archive.db"))?;
    let (source, out, size): (String, String, i64) = db.query_row(
        "select src,out,size from media where status='skipped'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(fs::canonicalize(source)?, fs::canonicalize(oversized)?);
    assert!(out.is_empty());
    assert_eq!(size, i64::try_from(LIMIT + 1)?);
    let copied: String = db.query_row("select out from media where status='ok'", [], |row| {
        row.get(0)
    })?;
    assert_eq!(fs::metadata(fixture.workdir.join(copied))?.len(), LIMIT);
    assert_eq!(fixture.workdir.join("media").read_dir()?.count(), 1);
    assert!(fs::read_to_string(fixture.workdir.join("index.html"))?
        .contains(r#""media_status":"skipped""#));
    Ok(())
}

#[test]
fn run_without_cached_key_does_not_create_an_archive() -> Result<()> {
    let fixture = Fixture::new()?;
    let no_key = fixture.command().args(["run", "--no-capture"]).output()?;
    assert!(!no_key.status.success());
    assert!(String::from_utf8(no_key.stderr)?.contains("没有可用的缓存密钥"));
    for output in ["keys.json", "archive.db", "export.jsonl", "index.html"] {
        assert!(!fixture.workdir.join(output).exists());
    }
    Ok(())
}

#[test]
fn decrypt_and_run_reject_workdir_owned_by_another_account() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::create_dir_all(&fixture.workdir)?;
    let db = Connection::open(fixture.workdir.join("archive.db"))?;
    db.execute_batch(
        "create table meta(k text primary key, v text);
         insert into meta values('wxid', 'another_account');",
    )?;
    for args in [&["decrypt"][..], &["run", "--no-capture"][..]] {
        let output = fixture.command().args(args).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains("归档目录属于另一个微信账号"));
    }
    assert!(!fixture.workdir.join("decrypted").exists());
    Ok(())
}
