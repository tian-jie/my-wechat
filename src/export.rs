use crate::{decrypt::message_shard_suffix, media, message, output};
use anyhow::{bail, Context, Result};
use chrono::Local;
use media::{Media, MediaResult};
use rayon::prelude::*;
use rusqlite::{
    params, types::ValueRef, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const BATCH_SIZE: usize = 2048;
const SCHEMA: &str = include_str!("assets/schema.sql");
const HTML: &str = include_str!("assets/viewer.html");
const HTML_LIMIT: usize = 4000;

pub(crate) struct Config {
    pub workdir: PathBuf,
    pub account_root: PathBuf,
    pub wxid: String,
    pub wxid_clean: String,
    pub workers: usize,
    pub max_media_bytes: u64,
    pub media_key: Option<([u8; 16], u8)>,
}

#[derive(Default)]
struct Stats {
    new: usize,
    duplicate: usize,
    fallback: usize,
    missing: usize,
    skipped: usize,
    saved: usize,
    processing: Duration,
    writing: Duration,
}

struct Row {
    uid: String,
    local_type: i64,
    ts: i64,
    compressed: bool,
    content: Vec<u8>,
    packed: Vec<u8>,
    sender_id: Option<i64>,
}

fn read_db(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("无法打开解密库 {}", path.display()))
}

fn blob(value: ValueRef<'_>) -> rusqlite::Result<Vec<u8>> {
    match value {
        ValueRef::Null => Ok(Vec::new()),
        ValueRef::Blob(b) | ValueRef::Text(b) => Ok(b.to_vec()),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn shards(path: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut found = Vec::new();
    for entry in path
        .read_dir()
        .context("找不到解密后的消息目录；请先运行 decrypt")?
    {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(raw) = name.to_str().and_then(message_shard_suffix) {
            let number: u64 = raw.parse()?;
            if raw != number.to_string() || !entry.file_type()?.is_file() {
                bail!("无效的消息分片：{}", entry.path().display());
            }
            found.push((number, entry.path()));
        }
    }
    found.sort_unstable_by_key(|e| e.0);
    if found.first().map(|e| e.0) != Some(0) {
        bail!("找不到解密后的 message_0.db；请先运行 decrypt");
    }
    Ok(found)
}

fn load_metadata(
    db: &Connection,
    decrypted: &Path,
) -> Result<(HashMap<String, String>, HashMap<String, String>)> {
    let mut names = HashMap::new();
    let contacts = decrypted.join("contact/contact.db");
    if contacts.try_exists()? {
        let src = read_db(&contacts)?;
        let mut read = src.prepare("select username, remark, nick_name from contact")?;
        let mut write = db.prepare(
            "insert or replace into contacts(username,name,remark,nick) values(?,?,?,?)",
        )?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            let username: Option<String> = row.get(0)?;
            let Some(username) = username else { continue };
            let remark = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let nick = row.get::<_, Option<String>>(2)?.unwrap_or_default();
            let name = [&remark, &nick, &username]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or(&username);
            write.execute(params![username, name, remark, nick])?;
            names.insert(username.clone(), name.clone());
        }
    }
    let mut talkers: HashMap<_, _> = names
        .keys()
        .map(|u| (format!("{:x}", md5::compute(u)), u.clone()))
        .collect();
    let sessions = decrypted.join("session/session.db");
    if sessions.try_exists()? {
        let src = read_db(&sessions)?;
        let mut stmt = src.prepare("select username from SessionTable")?;
        for username in stmt.query_map([], |r| r.get::<_, Option<String>>(0))? {
            if let Some(u) = username? {
                talkers.insert(format!("{:x}", md5::compute(&u)), u);
            }
        }
    }
    Ok((names, talkers))
}

struct Import<'a> {
    db: &'a Connection,
    config: &'a Config,
    pool: &'a rayon::ThreadPool,
    media: &'a Media,
    names: HashMap<String, String>,
    talkers: HashMap<String, String>,
    seen: HashSet<String>,
    stats: Stats,
}

impl Import<'_> {
    fn shard(&mut self, number: u64, path: &Path) -> Result<()> {
        let src = read_db(path)?;
        let name_table: Option<i64> = src
            .query_row(
                "select 1 from sqlite_master where type='table' and name='Name2Id'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut senders = HashMap::new();
        if name_table.is_some() {
            let mut query = src.prepare("select rowid, user_name from Name2Id")?;
            for entry in query.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })? {
                let (id, name) = entry?;
                if let Some(name) = name {
                    senders.insert(id, name);
                }
            }
        } else {
            eprintln!("message_{number} 缺少 Name2Id，无法识别发送者。");
        }
        let mut tables =
            src.prepare("select name from sqlite_master where type='table' and name glob 'Msg_*'")?;
        let prefix = if number == 0 {
            String::new()
        } else {
            format!("message_{number}:")
        };
        for table in tables.query_map([], |r| r.get::<_, String>(0))? {
            let table = table?;
            let hash = &table[4..];
            if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                eprintln!("message_{number} 跳过格式不符的消息表。");
                continue;
            }
            let talker = self
                .talkers
                .get(hash)
                .cloned()
                .unwrap_or_else(|| hash.to_owned());
            let talker_name = self
                .names
                .get(&talker)
                .cloned()
                .unwrap_or_else(|| talker.clone());
            let mut query = src
                .prepare(&format!(
                    "select local_id, local_type, create_time, message_content, packed_info_data,
                 WCDB_CT_message_content, real_sender_id from \"{table}\" order by create_time"
                ))
                .with_context(|| format!("message_{number} 中有无法读取的消息表"))?;
            let mut rows = query.query([])?;
            let mut batch = Vec::with_capacity(BATCH_SIZE);
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let uid = format!("{prefix}{table}:{id}");
                if !self.seen.insert(uid.clone()) {
                    self.stats.duplicate += 1;
                    continue;
                }
                batch.push(Row {
                    uid,
                    local_type: r.get(1)?,
                    ts: r.get(2)?,
                    compressed: r.get::<_, Option<i64>>(5)? == Some(4),
                    content: blob(r.get_ref(3)?)?,
                    packed: blob(r.get_ref(4)?)?,
                    sender_id: r.get(6)?,
                });
                if batch.len() == BATCH_SIZE {
                    self.batch(&batch, &table, &talker, &talker_name, &senders)?;
                    batch.clear();
                }
            }
            self.batch(&batch, &table, &talker, &talker_name, &senders)?;
        }
        Ok(())
    }

    fn batch(
        &mut self,
        batch: &[Row],
        table: &str,
        talker: &str,
        talker_name: &str,
        senders: &HashMap<i64, String>,
    ) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let media = self.media;
        let started = Instant::now();
        let parsed: Vec<_> = self.pool.install(|| {
            batch
                .par_iter()
                .map(|row| {
                    let decoded;
                    let (bytes, fallback) = if row.compressed && !row.content.is_empty() {
                        match zstd::stream::decode_all(row.content.as_slice()) {
                            Ok(bytes) => {
                                decoded = bytes;
                                (decoded.as_slice(), false)
                            }
                            Err(_) => (row.content.as_slice(), true),
                        }
                    } else {
                        (row.content.as_slice(), false)
                    };
                    let content = String::from_utf8_lossy(bytes);
                    let msg = message::parse(row.local_type, &content);
                    let saved = media.save(
                        &row.uid,
                        talker,
                        row.ts,
                        msg.kind,
                        &msg.md5,
                        &msg.title,
                        &row.packed,
                    )?;
                    Ok::<_, anyhow::Error>((msg, saved, fallback))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        self.stats.processing += started.elapsed();
        let started = Instant::now();
        let mut insert = self.db.prepare_cached(
            "insert into messages(uid,talker,talker_name,sender,sender_name,is_self,ts,local_type,
             kind,text,url,quoted,media_path,media_kind,src_table) values(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
        )?;
        let mut fts = self
            .db
            .prepare_cached("insert into msg_fts(text,talker_name,uid) values(?,?,?)")?;
        let mut insert_media = self.db.prepare_cached(
            "insert into media(id,uid,kind,name,src,out,size,status) values(?,?,?,?,?,?,?,?)",
        )?;
        for (row, (msg, saved, fallback)) in batch.iter().zip(parsed) {
            let sender = row
                .sender_id
                .and_then(|id| senders.get(&id))
                .map_or("", String::as_str);
            let is_self = sender == self.config.wxid || sender == self.config.wxid_clean;
            let sender_name = if is_self {
                "我"
            } else {
                self.names.get(sender).map_or(sender, String::as_str)
            };
            let (path, media_kind) = match &saved {
                MediaResult::Saved(item) => (item.path.as_str(), msg.kind),
                _ => ("", ""),
            };
            insert.execute(params![
                row.uid,
                talker,
                talker_name,
                sender,
                sender_name,
                is_self,
                row.ts,
                row.local_type,
                msg.kind,
                msg.text,
                msg.url,
                msg.quoted,
                path,
                media_kind,
                table
            ])?;
            fts.execute(params![msg.text, talker_name, row.uid])?;
            match saved {
                MediaResult::Saved(item) => {
                    let name = item.path.rsplit('/').next().unwrap_or(&item.path);
                    insert_media.execute(params![
                        row.uid,
                        row.uid,
                        msg.kind,
                        name,
                        item.source,
                        item.path,
                        i64::try_from(item.size)?,
                        "ok"
                    ])?;
                    self.stats.saved += 1;
                }
                MediaResult::Skipped { source, size } => {
                    insert_media.execute(params![
                        row.uid,
                        row.uid,
                        msg.kind,
                        source.file_name().unwrap_or_default().to_string_lossy(),
                        source.to_string_lossy(),
                        "",
                        i64::try_from(size)?,
                        "skipped"
                    ])?;
                    self.stats.skipped += 1;
                }
                MediaResult::Missing if matches!(msg.kind, "image" | "video" | "file") => {
                    self.stats.missing += 1
                }
                MediaResult::Missing => {}
            }
            self.stats.fallback += usize::from(fallback);
            self.stats.new += 1;
        }
        self.stats.writing += started.elapsed();
        Ok(())
    }
}

pub(crate) fn check_account(db: &Connection, wxid: &str) -> Result<()> {
    let prior: Option<String> = db
        .query_row("select v from meta where k='wxid'", [], |r| r.get(0))
        .optional()?;
    if prior.is_some_and(|id| id != wxid) {
        bail!("归档目录属于另一个微信账号，请使用单独的 --workdir");
    }
    Ok(())
}

pub(crate) fn run(config: Config) -> Result<()> {
    if config.workers == 0 {
        bail!("并行工作线程数必须大于 0");
    }
    let started = Instant::now();
    let decrypted = config.workdir.join("decrypted");
    let shards = shards(&decrypted.join("message"))?;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(config.workers)
        .build()?;
    let mut db = Connection::open(config.workdir.join("archive.db"))?;
    db.busy_timeout(Duration::ZERO)?;
    db.pragma_update(None, "cache_size", -131_072)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context("无法开启归档写事务；如果已有导出进程，请等待它结束")?;
    tx.execute_batch(SCHEMA)?;
    check_account(&tx, &config.wxid)?;
    println!(
        "Rust 导出：{} 个消息分片，{} 个处理线程",
        shards.len(),
        pool.current_num_threads()
    );
    let media = Media::new(
        &config.account_root,
        &config.workdir,
        config.media_key,
        config.max_media_bytes,
    )?;
    let (names, talkers) = load_metadata(&tx, &decrypted)?;
    let seen = {
        let mut query = tx.prepare("select uid from messages")?;
        let collection = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        collection
    };
    let mut import = Import {
        db: &tx,
        config: &config,
        pool: &pool,
        media: &media,
        names,
        talkers,
        seen,
        stats: Stats::default(),
    };
    for (number, path) in shards {
        let started = Instant::now();
        let prior = (import.stats.new, import.stats.duplicate);
        println!("开始导入 message_{number}.db");
        import
            .shard(number, &path)
            .with_context(|| format!("导入 message_{number}.db 失败"))?;
        println!(
            "  新增 {}，已存在 {}，耗时 {:.1}s",
            import.stats.new - prior.0,
            import.stats.duplicate - prior.1,
            started.elapsed().as_secs_f64()
        );
    }
    let stats = import.stats;
    tx.execute(
        "insert or replace into sessions(talker,name,msg_count,first_ts,last_ts)
         select talker,max(talker_name),count(*),min(ts),max(ts) from messages group by talker",
        [],
    )?;
    tx.execute(
        "insert or replace into meta(k,v) values('wxid',?),('built_at',?)",
        params![
            config.wxid,
            Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
        ],
    )?;
    println!("写出 JSONL、Markdown 和离线网页…");
    let generating = Instant::now();
    let files = output::generate(&tx, &config.workdir, HTML, HTML_LIMIT)?;
    tx.commit()?;
    files.publish()?;
    println!(
        "完成：共 {} 条，新增 {} 条，已存在 {} 条；媒体命中 {}，缺失 {}，超限 {}；耗时 {:.1}s",
        files_count(&db)?,
        stats.new,
        stats.duplicate,
        stats.saved,
        stats.missing,
        stats.skipped,
        started.elapsed().as_secs_f64()
    );
    println!(
        "  并行处理 {:.1}s，SQLite/FTS 写入 {:.1}s，生成文件及提交 {:.1}s",
        stats.processing.as_secs_f64(),
        stats.writing.as_secs_f64(),
        generating.elapsed().as_secs_f64()
    );
    if stats.fallback != 0 {
        eprintln!(
            "{} 条消息的 zstd 解压失败，已按未压缩内容读取。",
            stats.fallback
        );
    }
    Ok(())
}

fn files_count(db: &Connection) -> Result<i64> {
    Ok(
        db.query_row("select coalesce(sum(msg_count),0) from sessions", [], |r| {
            r.get(0)
        })?,
    )
}
