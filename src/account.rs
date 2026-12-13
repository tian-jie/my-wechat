use crate::decrypt::PRIMARY;
use aes::cipher::{Block, BlockDecrypt, KeyInit};
use aes::Aes128;
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const DATA: &str = "Library/Containers/com.tencent.xinWeChat/Data";
const EARLY_DATA: &str = "Library/Application Support/com.tencent.xinWeChat";
const V2: &[u8; 6] = b"\x07\x08V2\x08\x07";
const IMAGE_MAGIC: &[&[u8]] = &[b"\xff\xd8\xff", b"\x89PNG\r\n\x1a\n", b"GIF8", b"wxgf"];

pub(crate) struct Account {
    pub root: PathBuf,
    pub wxid: String,
    pub wxid_clean: String,
    container: PathBuf,
}

impl Account {
    pub(crate) fn db_storage(&self) -> PathBuf {
        self.root.join("db_storage")
    }

    pub(crate) fn message_db(&self) -> PathBuf {
        self.db_storage().join(PRIMARY)
    }

    pub(crate) fn media_key(&self) -> Result<Option<([u8; 16], u8)>> {
        let kvcomm_pattern = Regex::new(r"^key_([0-9]+)_")?;
        let wxid_pattern = Regex::new(r"[0-9]{6,}")?;
        let mut codes = kvcomm_codes(&self.container, &kvcomm_pattern);
        codes.extend(
            wxid_pattern
                .find_iter(&self.wxid)
                .map(|m| m.as_str().to_owned()),
        );
        if codes.is_empty() {
            return Ok(None);
        }

        let samples = image_samples(&self.root.join("msg/attach"));
        let mut seen = HashSet::new();
        for code in codes {
            let code = code.trim_start_matches('0');
            let code = if code.is_empty() { "0" } else { code };
            if !seen.insert(code.to_owned()) {
                continue;
            }
            let xor = code.bytes().fold(0u8, |low, digit| {
                low.wrapping_mul(10).wrapping_add(digit - b'0')
            });
            let ids = std::iter::once(self.wxid_clean.as_str())
                .chain((self.wxid_clean != self.wxid).then_some(self.wxid.as_str()));
            for id in ids {
                let hex = format!("{:x}", md5::compute(format!("{code}{id}")));
                let mut key = [0; 16];
                key.copy_from_slice(&hex.as_bytes()[..16]);
                if samples.is_empty() || validates(&key, &samples) {
                    return Ok(Some((key, xor)));
                }
            }
        }
        Ok(None)
    }
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn find_accounts() -> Result<Vec<Account>> {
    let home = home().ok_or_else(|| anyhow!("HOME is not set; cannot locate WeChat data"))?;
    find_accounts_in(&home)
}

fn find_accounts_in(home: &Path) -> Result<Vec<Account>> {
    let data = home.join(DATA);
    for container in [data.join("Documents"), data.join(EARLY_DATA)] {
        let entries = match fs::read_dir(container.join("xwechat_files")) {
            Ok(entries) => entries,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error).context("read WeChat account directory"),
        };
        let mut accounts = Vec::new();
        for entry in entries {
            let entry = entry.context("read WeChat account entry")?;
            let Ok(wxid) = entry.file_name().into_string() else {
                continue;
            };
            let root = entry.path();
            if wxid == "all_users" || !root.join("db_storage").is_dir() {
                continue;
            }
            accounts.push(Account {
                root,
                wxid_clean: clean_wxid(&wxid).to_owned(),
                wxid,
                container: container.clone(),
            });
        }
        if !accounts.is_empty() {
            accounts.sort_unstable_by(|a, b| a.wxid.cmp(&b.wxid));
            return Ok(accounts);
        }
    }
    Ok(Vec::new())
}

pub(crate) fn pick_account(accounts: Vec<Account>, wxid: Option<&str>) -> Result<Account> {
    if accounts.is_empty() {
        if home().is_some_and(|p| p.join(DATA).join(EARLY_DATA).join("2.0b4.0.9").is_dir()) {
            bail!("Only legacy WeChat 3.x data was found; upgrade to WeChat 4.x and sign in once");
        }
        bail!(
            "No local WeChat accounts found; enable local file storage and sign in to WeChat 4.x"
        );
    }
    if let Some(wxid) = wxid {
        return accounts
            .into_iter()
            .find(|account| account.wxid == wxid)
            .ok_or_else(|| {
                anyhow!(
                    "No local WeChat account matches --wxid; use the full account directory name"
                )
            });
    }
    let mut accounts = accounts.into_iter();
    let mut selected = accounts.next().expect("checked non-empty accounts");
    if accounts.len() != 0 {
        let mut largest = message_size(&selected)?;
        for account in accounts {
            let size = message_size(&account)?;
            if size > largest {
                selected = account;
                largest = size;
            }
        }
    }
    Ok(selected)
}

fn message_size(account: &Account) -> Result<u64> {
    match fs::metadata(account.message_db()) {
        Ok(metadata) => Ok(if metadata.is_file() {
            metadata.len()
        } else {
            0
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error).context("inspect account message database"),
    }
}

pub(crate) fn find_app() -> Option<PathBuf> {
    [PathBuf::from("/Applications")]
        .into_iter()
        .chain(home().map(|p| p.join("Applications")))
        .flat_map(|dir| [dir.join("WeChat.app"), dir.join("微信.app")])
        .find(|p| p.is_dir())
}

fn clean_wxid(wxid: &str) -> &str {
    if let Some(i) = wxid.strip_prefix("wxid_").and_then(|id| id.find('_')) {
        return &wxid[..5 + i];
    }
    if let Some((id, suffix)) = wxid.rsplit_once('_') {
        if suffix.len() == 4 && suffix.bytes().all(|c| c.is_ascii_hexdigit()) {
            return id;
        }
    }
    wxid
}

fn kvcomm_codes(container: &Path, pattern: &Regex) -> Vec<String> {
    let app_data = container.join("app_data");
    let mut statistics = Vec::new();
    let mut other = Vec::new();
    for entry in WalkDir::new(container)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(name) = entry
            .file_name()
            .to_str()
            .filter(|name| name.starts_with("key_"))
        else {
            continue;
        };
        let codes = if path.starts_with(&app_data) && name.ends_with(".statistic") {
            &mut statistics
        } else if path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|p| p == "kvcomm")
        {
            &mut other
        } else {
            continue;
        };
        if let Some(capture) = pattern.captures(name) {
            let code = &capture[1];
            if code.bytes().any(|c| c != b'0') && entry.metadata().is_ok_and(|m| m.len() > 0) {
                codes.push(code.to_owned());
            }
        }
    }
    statistics.extend(other);
    statistics
}

fn image_samples(attach: &Path) -> Vec<Option<[u8; 16]>> {
    WalkDir::new(attach)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension()? != "dat" {
                return None;
            }
            let mut file = File::open(path).ok()?;
            let mut signature = [0; 6];
            file.read_exact(&mut signature).ok()?;
            if &signature != V2 {
                return None;
            }
            let mut header_tail = [0; 9];
            let mut block = [0; 16];
            let valid = file.read_exact(&mut header_tail).is_ok()
                && u32::from_le_bytes(header_tail[..4].try_into().unwrap()) >= 16
                && file.read_exact(&mut block).is_ok();
            // A malformed V2 file counts as a sample but cannot validate any key.
            Some(valid.then_some(block))
        })
        .take(8)
        .collect()
}

fn validates(key: &[u8; 16], samples: &[Option<[u8; 16]>]) -> bool {
    let cipher = Aes128::new(key.into());
    samples.iter().flatten().any(|sample| {
        let mut block = Block::<Aes128>::from(*sample);
        cipher.decrypt_block(&mut block);
        IMAGE_MAGIC.iter().any(|magic| block.starts_with(magic))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;

    fn write(path: &Path, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    #[test]
    fn discovers_both_layouts_and_prefers_largest_message_database() {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir_all(fixture.path().join(DATA).join("Documents/xwechat_files")).unwrap();
        for layout in [EARLY_DATA, "Documents"] {
            let base = fixture.path().join(DATA).join(layout).join("xwechat_files");
            write(
                &base.join("first/db_storage/message/message_0.db"),
                &[0; 16],
            );
            write(
                &base.join("second/db_storage/message/message_0.db"),
                &[0; 32],
            );
            fs::create_dir_all(base.join("all_users/db_storage")).unwrap();
            fs::create_dir_all(base.join("no_db/msg")).unwrap();
            let accounts = find_accounts_in(fixture.path()).unwrap();
            assert_eq!(accounts.len(), 2);
            assert_eq!(accounts[0].root, base.join("first"));
            assert_eq!(pick_account(accounts, None).unwrap().wxid, "second");
            let accounts = find_accounts_in(fixture.path()).unwrap();
            assert_eq!(pick_account(accounts, Some("first")).unwrap().wxid, "first");
            assert!(
                pick_account(find_accounts_in(fixture.path()).unwrap(), Some("absent")).is_err()
            );
        }
    }

    #[test]
    fn checks_later_kvcomm_codes_and_a_normalized_account_id() {
        let fixture = tempfile::tempdir().unwrap();
        let container = fixture.path().join(DATA).join("Documents");
        let root = container.join("xwechat_files/custom_account_12Ab");
        fs::create_dir_all(root.join("db_storage")).unwrap();
        write(
            &container.join("app_data/net/kvcomm/key_1234_5678_input.statistic"),
            b"fixture",
        );
        write(
            &container.join("other/kvcomm/key_000123456789_111111111_input"),
            b"fixture",
        );
        let account = find_accounts_in(fixture.path()).unwrap().remove(0);
        assert_eq!(account.wxid_clean, "custom_account");
        let key = *b"99cd5135a8c7d0f9";
        let mut block = Block::<Aes128>::from(*b"\x89PNG\r\n\x1a\n00000000");
        Aes128::new((&key).into()).encrypt_block(&mut block);
        let mut sample = V2.to_vec();
        sample.extend_from_slice(&16u32.to_le_bytes());
        sample.extend_from_slice(&[0; 5]);
        sample.extend_from_slice(&block);
        let image = root.join("msg/attach/chat/month/Img/sample.dat");
        write(&image, &sample);
        assert_eq!(account.media_key().unwrap(), Some((key, 0x15)));

        sample[6] = 15;
        write(&image, &sample);
        assert!(account.media_key().unwrap().is_none());
    }

    #[test]
    fn preserves_legacy_normalization_and_non_device_suffixes() {
        assert_eq!(clean_wxid("wxid_fixture_1a2b"), "wxid_fixture");
        assert_eq!(clean_wxid("custom_account_work"), "custom_account_work");
    }
}
