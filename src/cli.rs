use crate::{account, decrypt, export, key, output};
use anyhow::{bail, Context, Result};
use chrono::Local;
use clap::{Args, Parser, Subcommand};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{Read, Write},
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    process::Command,
    thread,
};
use tempfile::NamedTempFile;

#[derive(Parser)]
#[command(
    name = "wxarchive",
    version,
    about = "微信聊天记录本地归档（macOS 4.x）"
)]
struct Cli {
    #[arg(short, long, global = true, help = "工作目录（默认 ./wxarchive_data）")]
    workdir: Option<PathBuf>,
    #[arg(long, global = true, help = "指定账号（默认自动选择）")]
    wxid: Option<String>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 环境与数据自检
    Doctor,
    /// 采集并保存数据库密钥
    Key(KeyOptions),
    /// 使用缓存密钥并行解密数据库
    Decrypt(Workers),
    /// 处理媒体、入库并生成导出文件
    Export(ExportOptions),
    /// 全流程：取密钥、解密、入库与导出
    Run {
        #[command(flatten)]
        key: KeyOptions,
        #[command(flatten)]
        export: ExportOptions,
        #[arg(long, help = "只使用缓存密钥，不重新附加微信")]
        no_capture: bool,
    },
    /// 搜索消息文本
    Search {
        keyword: String,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// 列出已归档的会话
    List,
}

#[derive(Args)]
struct KeyOptions {
    #[arg(long, default_value = "45", help = "断点观察秒数")]
    seconds: NonZeroU64,
    #[arg(long, help = "附加已经运行的微信，不重启")]
    no_restart: bool,
}

#[derive(Args)]
struct Workers {
    #[arg(long, help = "并行线程数（默认逻辑 CPU 数）")]
    jobs: Option<NonZeroUsize>,
}

impl Workers {
    fn count(&self) -> usize {
        self.jobs
            .or_else(|| thread::available_parallelism().ok())
            .map_or(1, NonZeroUsize::get)
    }
}

#[derive(Args)]
struct ExportOptions {
    #[command(flatten)]
    workers: Workers,
    #[arg(long, default_value_t = 50, help = "文件或视频的拷贝体积上限（MiB）")]
    max_media_mb: u64,
}

#[derive(Deserialize, Serialize)]
struct SavedKey {
    db_key: String,
    #[serde(default = "default_rounds")]
    kdf_rounds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    captured_at: Option<String>,
}

fn default_rounds() -> u32 {
    256_000
}

type KeyCache = BTreeMap<String, serde_json::Value>;

fn load_keys(workdir: &Path) -> Result<KeyCache> {
    let path = workdir.join("keys.json");
    match fs::File::open(&path) {
        Ok(file) => serde_json::from_reader(file).context("无法解析 keys.json"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).context("无法读取 keys.json"),
    }
}

fn cache_key(cache: &KeyCache, account: &account::Account) -> Result<Option<key::MatchedKey>> {
    let Some(value) = cache.get(&account.wxid) else {
        return Ok(None);
    };
    let saved: SavedKey = serde_json::from_value(value.clone()).context("缓存密钥记录格式无效")?;
    let mut key = [0; 32];
    hex::decode_to_slice(&saved.db_key, &mut key).context("缓存密钥必须是 32 字节十六进制")?;
    if saved.kdf_rounds == 0 {
        bail!("缓存密钥的 KDF 轮数无效");
    }
    let mut page = [0; decrypt::PAGE];
    fs::File::open(account.message_db())
        .and_then(|mut source| source.read_exact(&mut page))
        .context("无法读取主消息库首页以验证缓存密钥")?;
    Ok(
        decrypt::matches_key(page, &key, saved.kdf_rounds).then_some(key::MatchedKey {
            key,
            rounds: saved.kdf_rounds,
        }),
    )
}

fn capture_and_cache(
    workdir: &Path,
    account: &account::Account,
    opts: KeyOptions,
    mut cache: KeyCache,
) -> Result<key::MatchedKey> {
    eprintln!("SIP 状态：{}（仅供诊断）", sip_status());
    let result = key::run(key::Config {
        app: account::find_app(),
        message_db: account.message_db(),
        seconds: opts.seconds.get(),
        restart: !opts.no_restart,
    })?;
    cache.insert(
        account.wxid.clone(),
        serde_json::to_value(SavedKey {
            db_key: hex::encode(result.key),
            kdf_rounds: result.rounds,
            captured_at: Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
        })?,
    );
    let mut file = NamedTempFile::new_in(workdir)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &cache)?;
    file.as_file_mut().write_all(b"\n")?;
    file.persist(workdir.join("keys.json"))
        .context("无法更新密钥缓存")?;
    println!(
        "已保存到 {}（权限 600）",
        workdir.join("keys.json").display()
    );
    Ok(result)
}

fn decrypt_archive(
    workdir: &Path,
    account: &account::Account,
    matched: key::MatchedKey,
    workers: &Workers,
) -> Result<()> {
    decrypt::run(decrypt::Config {
        source: account.db_storage(),
        output: workdir.join("decrypted"),
        key: matched.key,
        rounds: matched.rounds,
        workers: workers.count(),
    })
}

fn export_archive(
    workdir: PathBuf,
    account: account::Account,
    options: ExportOptions,
) -> Result<()> {
    let max_media_bytes = options
        .max_media_mb
        .checked_mul(1024 * 1024)
        .context("媒体体积上限过大")?;
    let media_key = account.media_key()?;
    if media_key.is_none() {
        eprintln!("媒体密钥派生失败，无法解码需要密钥的图片。");
    }
    export::run(export::Config {
        workdir: workdir.clone(),
        account_root: account.root,
        wxid: account.wxid,
        wxid_clean: account.wxid_clean,
        workers: options.workers.count(),
        max_media_bytes,
        media_key,
    })?;
    println!(
        "导出目录：{}（archive.db、export.jsonl、chats.md、index.html）",
        workdir.display()
    );
    Ok(())
}

fn archive_db(workdir: &Path) -> Result<Connection> {
    let path = workdir.join("archive.db");
    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).with_context(|| {
        format!(
            "无法打开归档 {}；若尚未生成，请先运行 wxarchive run",
            path.display()
        )
    })
}

fn list(workdir: &Path) -> Result<()> {
    let db = archive_db(workdir)?;
    let mut query = db.prepare(
        "select talker,name,msg_count,first_ts,last_ts from sessions order by last_ts desc",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let talker: String = row.get(0)?;
        let name = row
            .get::<_, Option<String>>(1)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| talker.clone());
        println!(
            "{:28} {:16} {:5} 条  {} ~ {}",
            name.chars().take(26).collect::<String>(),
            talker.chars().take(16).collect::<String>(),
            row.get::<_, i64>(2)?,
            output::timestamp(row.get(3)?, "%Y-%m-%d")?,
            output::timestamp(row.get(4)?, "%Y-%m-%d")?,
        );
    }
    Ok(())
}

fn search(workdir: &Path, keyword: &str, limit: usize) -> Result<()> {
    let needle = keyword.trim();
    if needle.is_empty() {
        bail!("搜索词不能为空");
    }
    let db = archive_db(workdir)?;
    let limit = i64::try_from(limit).context("搜索结果上限过大")?;
    let fts = needle.chars().count() >= 3;
    let (sql, pattern) = if fts {
        (
            "select m.ts,m.talker_name,m.sender_name,m.is_self,m.text,m.media_path
          from msg_fts join messages m on m.uid=msg_fts.uid where msg_fts match ?
          order by m.ts desc limit ?",
            format!("\"{}\"", needle.replace('"', "\"\"")),
        )
    } else {
        (
            "select ts,talker_name,sender_name,is_self,text,media_path
          from messages where text like ? escape '\\' order by ts desc limit ?",
            format!(
                "%{}%",
                needle
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            ),
        )
    };
    let mut query = db.prepare(sql)?;
    let mut rows = query.query(params![pattern, limit])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let ts = row.get(0)?;
        let talker = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let sender = if row.get(3)? {
            "我".to_owned()
        } else {
            row.get::<_, Option<String>>(2)?.unwrap_or_default()
        };
        let text = row
            .get::<_, Option<String>>(4)?
            .unwrap_or_default()
            .replace('\n', " ");
        println!(
            "[{}] {talker} · {sender}：{}",
            output::timestamp(ts, "%Y-%m-%d %H:%M:%S")?,
            text.chars().take(160).collect::<String>()
        );
        if let Some(media) = row.get::<_, Option<String>>(5)?.filter(|s| !s.is_empty()) {
            println!("        → {media}");
        }
        count += 1;
    }
    println!("\n共 {count} 条");
    Ok(())
}

fn sip_status() -> String {
    Command::new("/usr/bin/csrutil")
        .arg("status")
        .output()
        .ok()
        .filter(|result| result.status.success())
        .map_or_else(
            || "未知".into(),
            |result| String::from_utf8_lossy(&result.stdout).trim().to_owned(),
        )
}

fn doctor(workdir: &Path, wxid: Option<&str>) -> Result<()> {
    println!("== 环境 ==");
    match account::find_app() {
        Some(path) => println!("  微信客户端   {}", path.display()),
        None => println!("  微信客户端   未找到"),
    }
    println!("  SIP          {}", sip_status());
    let lldb = Command::new("/usr/bin/xcrun")
        .args(["--find", "lldb"])
        .output();
    println!(
        "  LLDB         {}",
        if lldb.is_ok_and(|p| p.status.success()) {
            "可用"
        } else {
            "未找到"
        }
    );
    Connection::open_in_memory()?
        .execute_batch("create virtual table t using fts5(a, tokenize='trigram')")?;
    println!("  SQLite FTS5  可用（含 trigram）");
    let accounts = account::find_accounts()?;
    println!("\n== 账号 ==");
    for candidate in &accounts {
        println!(
            "  {} · 消息库{}",
            candidate.wxid,
            if candidate.message_db().is_file() {
                "存在"
            } else {
                "缺失"
            }
        );
    }
    let account = account::pick_account(accounts, wxid)?;
    let cache = load_keys(workdir)?;
    let status = if !cache.contains_key(&account.wxid) {
        "未抓取"
    } else if cache_key(&cache, &account)?.is_some() {
        "有效"
    } else {
        "失效"
    };
    println!("  数据库密钥   {status}");
    println!(
        "  媒体密钥     {}",
        if account.media_key()?.is_some() {
            "有效"
        } else {
            "无法派生"
        }
    );
    println!("\n== 归档 ==");
    if workdir.join("archive.db").try_exists()? {
        let db = archive_db(workdir)?;
        let messages: i64 = db.query_row("select count(*) from messages", [], |row| row.get(0))?;
        let sessions: i64 = db.query_row("select count(*) from sessions", [], |row| row.get(0))?;
        println!("  消息 / 会话  {messages} / {sessions}");
    } else {
        println!("  还没有归档（运行 wxarchive run）");
    }
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    let cli = Cli::parse();
    let path = cli
        .workdir
        .or_else(|| {
            env::var_os("WXARCHIVE_DIR")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("wxarchive_data"));
    let workdir = std::path::absolute(path)?;
    let action = match cli.action {
        Action::Doctor => return doctor(&workdir, cli.wxid.as_deref()),
        Action::List => return list(&workdir),
        Action::Search { keyword, limit } => return search(&workdir, &keyword, limit),
        action => action,
    };
    let account = account::pick_account(account::find_accounts()?, cli.wxid.as_deref())?;
    if matches!(&action, Action::Decrypt(_) | Action::Run { .. })
        && workdir.join("archive.db").try_exists()?
    {
        export::check_account(&archive_db(&workdir)?, &account.wxid)?;
    }
    fs::create_dir_all(&workdir)?;
    match action {
        Action::Key(opts) => {
            let cache = load_keys(&workdir)?;
            capture_and_cache(&workdir, &account, opts, cache)?;
            Ok(())
        }
        Action::Decrypt(workers) => {
            let cache = load_keys(&workdir)?;
            let matched = cache_key(&cache, &account)?
                .context("没有可用的缓存密钥，请先运行 wxarchive key")?;
            decrypt_archive(&workdir, &account, matched, &workers)
        }
        Action::Export(opts) => export_archive(workdir, account, opts),
        Action::Run {
            key,
            export,
            no_capture,
        } => {
            let cache = load_keys(&workdir)?;
            let matched = match cache_key(&cache, &account)? {
                Some(matched) => {
                    println!("复用已保存的密钥。");
                    matched
                }
                None if no_capture => bail!("没有可用的缓存密钥，且指定了 --no-capture"),
                None => capture_and_cache(&workdir, &account, key, cache)?,
            };
            decrypt_archive(&workdir, &account, matched, &export.workers)?;
            export_archive(workdir, account, export)
        }
        Action::Doctor | Action::List | Action::Search { .. } => unreachable!(),
    }
}
