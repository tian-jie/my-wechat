use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use sha2::Sha512;
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use walkdir::WalkDir;

pub(crate) const PAGE: usize = 4096;
const SALT: usize = 16;
const IV: usize = 16;
const BODY_END: usize = PAGE - 80;
const HEADER: &[u8; SALT] = b"SQLite format 3\0";
pub(crate) const PRIMARY: &str = "message/message_0.db";

pub(crate) struct Config {
    pub source: PathBuf,
    pub output: PathBuf,
    pub key: [u8; 32],
    pub rounds: u32,
    pub workers: usize,
}

enum Outcome {
    Written(u64),
    Skipped,
}

fn read_page(reader: &mut impl Read, page: &mut [u8; PAGE]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < PAGE {
        match reader.read(&mut page[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn decrypt_page(page: &mut [u8; PAGE], start: usize, key: &[u8; 32]) -> Result<()> {
    let (body, reserve) = page.split_at_mut(BODY_END);
    cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &reserve[..IV])
        .map_err(|_| anyhow::anyhow!("无效的 AES 密钥或 IV 长度"))?
        .decrypt_padded_mut::<NoPadding>(&mut body[start..])
        .map_err(|_| anyhow::anyhow!("加密页未对齐到 AES 块大小"))?;
    Ok(())
}

fn first_page_key(page: &[u8; PAGE], raw_key: &[u8; 32], rounds: u32) -> [u8; 32] {
    let mut key = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(raw_key, &page[..SALT], rounds, &mut key);
    key
}

pub(crate) fn matches_key(mut page: [u8; PAGE], raw_key: &[u8; 32], rounds: u32) -> bool {
    if page.starts_with(HEADER) {
        return false;
    }
    let key = first_page_key(&page, raw_key, rounds);
    decrypt_page(&mut page, SALT, &key).is_ok() && valid_header(&page)
}

fn valid_header(page: &[u8; PAGE]) -> bool {
    page[SALT..SALT + 2] == [0x10, 0x00] && page[21..24] == [64, 32, 32]
}

pub(crate) fn message_shard_suffix(name: &str) -> Option<&str> {
    let number = name.strip_prefix("message_")?.strip_suffix(".db")?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then_some(number)
}

fn decrypt_file(
    source_root: &Path,
    relative: &Path,
    output: &Path,
    raw_key: &[u8; 32],
    rounds: u32,
) -> Result<Outcome> {
    let output = output.join(relative);
    let source = source_root.join(relative);
    let mut source = BufReader::with_capacity(128 * 1024, File::open(source)?);
    let mut page = [0; PAGE];
    if read_page(&mut source, &mut page)? != PAGE || page.starts_with(HEADER) {
        return Ok(Outcome::Skipped);
    }

    let key = first_page_key(&page, raw_key, rounds);
    decrypt_page(&mut page, SALT, &key)?;
    if !valid_header(&page) {
        bail!("密钥或 KDF 轮数不匹配");
    }
    page[..SALT].copy_from_slice(HEADER);

    let parent = output.parent().context("缺少解密输出的父目录")?;
    fs::create_dir_all(parent)?;
    if parent.canonicalize()?.starts_with(source_root) {
        bail!("解密输出不能覆盖原始数据库");
    }
    let mut temp = NamedTempFile::new_in(parent)?;
    let bytes = {
        let mut writer = BufWriter::with_capacity(128 * 1024, temp.as_file_mut());
        writer.write_all(&page)?;
        let mut bytes = PAGE as u64;
        loop {
            let size = read_page(&mut source, &mut page)?;
            if size == 0 {
                break;
            }
            if size != PAGE {
                bail!("数据库末页不完整：{size}/{PAGE} 字节");
            }
            decrypt_page(&mut page, 0, &key)?;
            writer.write_all(&page)?;
            bytes += PAGE as u64;
        }
        writer.flush()?;
        bytes
    };
    temp.persist(output).context("无法替换已解密文件")?;
    Ok(Outcome::Written(bytes))
}

pub(crate) fn run(config: Config) -> Result<()> {
    if config.rounds == 0 || config.workers == 0 {
        bail!("KDF 轮数和并行线程数必须大于 0");
    }
    let source = config
        .source
        .canonicalize()
        .context("无法打开源数据库目录")?;
    if !source.join(PRIMARY).is_file() {
        bail!("找不到主消息库 {PRIMARY}");
    }
    fs::create_dir_all(&config.output)?;
    let output = config
        .output
        .canonicalize()
        .context("无法打开解密输出目录")?;
    if output.starts_with(&source) {
        bail!("解密输出目录不能位于原始数据库目录内");
    }
    let mut databases = Vec::new();
    for entry in WalkDir::new(&source) {
        let entry = entry.context("扫描原始数据库目录失败")?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "db") {
            databases.push(entry.into_path().strip_prefix(&source)?.to_owned());
        }
    }
    databases.sort_unstable();
    let workers = config.workers.min(databases.len()).max(1);
    println!(
        "Rust 解密：{} 个库，{} 个处理线程",
        databases.len(),
        workers
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?;
    let results: Vec<_> = pool.install(|| {
        databases
            .par_iter()
            .map(|rel| {
                let result = decrypt_file(&source, rel, &output, &config.key, config.rounds);
                (rel, result)
            })
            .collect()
    });

    let mut ok = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut primary_written = false;
    let mut incomplete_shards = Vec::new();
    for (rel, result) in results {
        if !matches!(&result, Ok(Outcome::Written(_)))
            && rel.parent() == Some(Path::new("message"))
            && rel
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(message_shard_suffix)
                .is_some()
        {
            incomplete_shards.push(rel.display().to_string());
        }
        match result {
            Ok(Outcome::Written(size)) => {
                primary_written |= rel == Path::new(PRIMARY);
                ok += 1;
                println!("  ok   {:42} {:9} B", rel.display(), size);
            }
            Ok(Outcome::Skipped) => skipped += 1,
            Err(error) => {
                failed += 1;
                eprintln!("  FAIL {} {error:#}", rel.display());
            }
        }
    }
    println!("解密完成：{ok} 个成功，{failed} 个失败，{skipped} 个跳过");
    if !primary_written {
        bail!("主消息库没有成功解密；不会继续导出旧副本");
    }
    if !incomplete_shards.is_empty() {
        bail!(
            "消息分片没有成功解密，停止导出：{}",
            incomplete_shards.join("、")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;

    fn fixture_db(path: &Path, raw_key: &[u8; 32], rounds: u32) -> Result<Vec<u8>> {
        let mut plain = vec![b'a'; PAGE * 2];
        plain[..SALT].copy_from_slice(HEADER);
        plain[SALT..SALT + 8].copy_from_slice(&[0x10, 0, 1, 1, 80, 64, 32, 32]);
        plain[PAGE..].fill(b'b');
        let mut cipher = plain.clone();
        cipher[..SALT].fill(b's');
        let first = cipher[..PAGE].try_into()?;
        let key = first_page_key(first, raw_key, rounds);
        let (pages, _) = cipher.as_chunks_mut::<PAGE>();
        for (index, page) in pages.iter_mut().enumerate() {
            let start = if index == 0 { SALT } else { 0 };
            let (body, reserve) = page.split_at_mut(BODY_END);
            cbc::Encryptor::<aes::Aes256>::new_from_slices(&key, &reserve[..IV])
                .expect("fixed key and IV sizes")
                .encrypt_padded_mut::<NoPadding>(&mut body[start..], BODY_END - start)
                .expect("whole AES blocks");
        }
        fs::create_dir_all(path.parent().context("missing fixture parent directory")?)?;
        fs::write(path, cipher)?;
        Ok(plain)
    }

    #[test]
    fn decrypts_multiple_shards_without_replaying_wal() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let output = tmp.path().join("decrypted");
        let key = [42; 32];
        let rounds = 4000;
        let secondary = "message/message_1.db";
        let expected = fixture_db(&source.join(PRIMARY), &key, rounds)?;
        fixture_db(&source.join(secondary), &key, rounds)?;
        let wal = "message/message_0.db-wal";
        fs::write(source.join(wal), b"not part of the main database")?;
        run(Config {
            source,
            output: output.clone(),
            key,
            rounds,
            workers: 2,
        })?;
        assert_eq!(fs::read(output.join(PRIMARY))?, expected);
        assert_eq!(fs::read(output.join(secondary))?, expected);
        assert!(!output.join(wal).exists());
        Ok(())
    }

    #[test]
    fn wrong_key_does_not_replace_a_previous_decrypted_shard() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let output = tmp.path().join("decrypted");
        let rounds = 4000;
        fixture_db(&source.join(PRIMARY), &[42; 32], rounds)?;
        fs::create_dir_all(output.join("message"))?;
        let previous = output.join(PRIMARY);
        fs::write(&previous, b"previous export")?;

        assert!(run(Config {
            source,
            output,
            key: [0; 32],
            rounds,
            workers: 1
        })
        .is_err());
        assert_eq!(fs::read(previous)?, b"previous export");
        Ok(())
    }

    #[test]
    fn truncated_secondary_shard_fails_and_preserves_its_previous_copy() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let output = tmp.path().join("decrypted");
        let key = [42; 32];
        let rounds = 4000;
        let secondary = "message/message_1.db";
        fixture_db(&source.join(PRIMARY), &key, rounds)?;
        fixture_db(&source.join(secondary), &key, rounds)?;
        File::options()
            .write(true)
            .open(source.join(secondary))?
            .set_len((PAGE * 2 - 1) as u64)?;
        fs::create_dir_all(output.join("message"))?;
        fs::write(output.join(secondary), b"previous shard")?;

        let error = run(Config {
            source,
            output: output.clone(),
            key,
            rounds,
            workers: 2,
        })
        .unwrap_err();
        assert!(error.to_string().contains(secondary));
        assert_eq!(fs::read(output.join(secondary))?, b"previous shard");
        Ok(())
    }
}
