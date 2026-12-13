use aes::cipher::{Block, BlockDecrypt, KeyInit};
use aes::Aes128;
use anyhow::{ensure, Context, Result};
use chrono::{Local, TimeZone};
use regex::bytes::Regex;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;
use tempfile::NamedTempFile;
use walkdir::WalkDir;

const V2: &[u8] = b"\x07\x08V2\x08\x07";
const HEADER_LEN: usize = 15;
const BLOCK_LEN: usize = 16;

#[derive(Debug)]
pub struct Saved {
    pub path: String,
    pub source: String,
    pub size: u64,
}

#[derive(Debug)]
pub enum MediaResult {
    Saved(Saved),
    Missing,
    Skipped { source: PathBuf, size: u64 },
}

type PathIndex = HashMap<String, Vec<PathBuf>>;

#[derive(Default)]
struct Images {
    paths: Vec<PathBuf>,
    names: HashMap<String, Vec<usize>>,
    modified: Vec<(f64, usize)>,
}

pub struct Media {
    attach_dir: PathBuf,
    file_dir: PathBuf,
    out_dir: PathBuf,
    key: Option<([u8; 16], u8)>,
    max_bytes: u64,
    hex32: Regex,
    images: HashMap<String, Images>,
    videos: PathIndex,
    files: PathIndex,
}

impl Media {
    pub fn new(
        account_root: &Path,
        workdir: &Path,
        key: Option<([u8; 16], u8)>,
        max_bytes: u64,
    ) -> Result<Self> {
        let msg_dir = account_root.join("msg");
        let attach_dir = msg_dir.join("attach");
        let file_dir = msg_dir.join("file");
        let out_dir = workdir.join("media");
        ensure!(
            !fs::symlink_metadata(&msg_dir).is_ok_and(|m| m.is_symlink()),
            "account message directory must not be a symlink"
        );
        let mut images: HashMap<String, Images> = HashMap::new();
        for path in walk_files(&attach_dir) {
            let Some(name) = file_name(&path).filter(|n| n.ends_with(".dat")) else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(&attach_dir) else {
                continue;
            };
            let mut parts = relative.iter();
            let Some(chat) = parts.next().and_then(|part| part.to_str()) else {
                continue;
            };
            if parts.next().is_none() {
                continue;
            }
            images
                .entry(chat.to_owned())
                .or_default()
                .insert(name.to_owned(), path);
        }
        for chat in images.values_mut() {
            chat.modified.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }

        let mut videos = index_paths(&msg_dir.join("video"), |p| {
            match p.extension()?.to_str()? {
                "mp4" | "mov" => p.file_stem()?.to_str(),
                _ => None,
            }
        });
        for paths in videos.values_mut() {
            // Prefer a file in the current directory over matches deeper in the tree.
            paths.sort_unstable_by(|a, b| {
                a.parent().cmp(&b.parent()).then_with(|| {
                    // Prefer .mp4 over .mov within the same directory.
                    b.extension().cmp(&a.extension())
                })
            });
        }
        let mut files = index_paths(&file_dir, file_name);
        for paths in files.values_mut() {
            paths.sort_unstable_by(|a, b| a.parent().cmp(&b.parent()));
        }
        fs::create_dir_all(&out_dir).context("create media directory")?;
        ensure!(
            fs::symlink_metadata(&out_dir)?.is_dir(),
            "media output directory must not be a symlink"
        );
        Ok(Self {
            attach_dir,
            file_dir,
            out_dir,
            key,
            max_bytes,
            hex32: Regex::new(r"[0-9a-f]{32}")?,
            images,
            videos,
            files,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save(
        &self,
        uid: &str,
        talker: &str,
        ts: i64,
        kind: &str,
        md5: &str,
        title: &str,
        packed: &[u8],
    ) -> Result<MediaResult> {
        match kind {
            "image" => self.save_image(uid, talker, ts, md5, packed),
            "video" => {
                let src = std::iter::once(md5)
                    .chain(self.packed_names(packed))
                    .filter(|name| !name.is_empty())
                    .find_map(|name| self.videos.get(name).and_then(|paths| paths.first()));
                let Some(src) = src else {
                    return Ok(MediaResult::Missing);
                };
                let label = safe_name(src.file_stem().and_then(|s| s.to_str()).unwrap_or(""), 12);
                let ext = src.extension().and_then(|s| s.to_str()).unwrap_or("mp4");
                self.copy(src, format!("{}_{label}.{ext}", uid_hash(uid)))
            }
            "file" => {
                let Some(paths) = self.files.get(title) else {
                    return Ok(MediaResult::Missing);
                };
                let month_dir = month(ts).map(|m| self.file_dir.join(m));
                let src = paths
                    .iter()
                    .find(|p| month_dir.as_deref() == p.parent())
                    .unwrap_or(&paths[0]);
                self.copy(src, format!("{}_{}", uid_hash(uid), file_label(title)))
            }
            _ => Ok(MediaResult::Missing),
        }
    }

    fn packed_names<'a>(&'a self, packed: &'a [u8]) -> impl Iterator<Item = &'a str> {
        self.hex32
            .find_iter(packed)
            .filter_map(|m| std::str::from_utf8(m.as_bytes()).ok())
    }

    fn save_image(
        &self,
        uid: &str,
        talker: &str,
        ts: i64,
        md5: &str,
        packed: &[u8],
    ) -> Result<MediaResult> {
        let chat = uid_hash(talker);
        let Some(images) = self.images.get(&chat) else {
            return Ok(MediaResult::Missing);
        };
        let month_dir = month(ts)
            .map(|m| self.attach_dir.join(chat).join(m).join("Img"))
            .filter(|p| p.is_dir());
        let mut names = self.packed_names(packed).peekable();
        let xml_name = (names.peek().is_none() && !md5.is_empty()).then_some(md5);
        for src in images.candidates(ts, month_dir.as_deref(), names.chain(xml_name)) {
            if !fs::symlink_metadata(src).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let raw = match fs::read(src) {
                Ok(raw) => raw,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).context("read cached image"),
            };
            let data = decode_image(raw, self.key);
            let ext = image_extension(&data);
            let source = file_name(src).unwrap_or("");
            let label = safe_name(source.split('.').next().unwrap_or(""), 12);
            let stem = format!("{}_{label}", uid_hash(uid));

            if ext == "wxgf" {
                let name = format!("{stem}.png");
                if let Some(size) = wxgf_to_png(&data, &self.out_dir, &name)? {
                    return Ok(saved(name, source.to_owned(), size));
                }
            }
            let name = format!("{stem}.{ext}");
            publish(&self.out_dir, &name, |file| {
                file.write_all(&data).context("write archived image")?;
                Ok(true)
            })?;
            return Ok(saved(name, source.to_owned(), data.len() as u64));
        }
        Ok(MediaResult::Missing)
    }

    fn copy(&self, src: &Path, name: String) -> Result<MediaResult> {
        let metadata = match fs::symlink_metadata(src) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(MediaResult::Missing),
            Err(e) => return Err(e).context("read cached media metadata"),
        };
        if !metadata.is_file() {
            return Ok(MediaResult::Missing);
        }
        if metadata.len() > self.max_bytes {
            return Ok(MediaResult::Skipped {
                source: src.to_owned(),
                size: metadata.len(),
            });
        }
        let mut input = File::open(src).context("open cached media")?;
        let size = publish(&self.out_dir, &name, |file| {
            io::copy(&mut input, file).context("copy archived media")?;
            Ok(true)
        })?
        .context("no copied media output")?;
        Ok(saved(name, src.to_string_lossy().into_owned(), size))
    }
}

impl Images {
    fn insert(&mut self, name: String, path: PathBuf) {
        let index = self.paths.len();
        if let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified()) {
            let seconds = match mtime.duration_since(SystemTime::UNIX_EPOCH) {
                Ok(d) => d.as_secs_f64(),
                Err(e) => -e.duration().as_secs_f64(),
            };
            self.modified.push((seconds, index));
        }
        self.names.entry(name).or_default().push(index);
        self.paths.push(path);
    }

    fn candidates<'a>(
        &'a self,
        ts: i64,
        month_dir: Option<&Path>,
        names: impl Iterator<Item = &'a str>,
    ) -> Vec<&'a Path> {
        let in_scope = |p: &Path| month_dir.is_none_or(|dir| p.starts_with(dir));
        let mut paths = Vec::new();
        for name in names {
            for suffix in ["_h.dat", ".dat", "_t.dat"] {
                if let Some(indices) = self.names.get(&format!("{name}{suffix}")) {
                    paths.extend(
                        indices
                            .iter()
                            .map(|&i| self.paths[i].as_path())
                            .filter(|p| in_scope(p)),
                    );
                }
            }
        }
        if paths.is_empty() {
            let ts = ts as f64;
            let first = self
                .modified
                .partition_point(|(mtime, _)| *mtime < ts - 180.0);
            let mut nearest = self.modified[first..]
                .iter()
                .take_while(|(mtime, _)| *mtime <= ts + 180.0)
                .map(|&(mtime, i)| ((mtime - ts).abs(), self.paths[i].as_path()))
                .filter(|(_, p)| in_scope(p))
                .collect::<Vec<_>>();
            nearest.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
            paths.extend(nearest.into_iter().take(3).map(|(_, p)| p));
        }
        paths.sort_unstable_by(|a, b| {
            image_quality(a)
                .cmp(&image_quality(b))
                .then_with(|| a.cmp(b))
        });
        paths.dedup();
        paths
    }
}

fn walk_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    WalkDir::new(root)
        .follow_root_links(false)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
}

fn index_paths(root: &Path, key: impl Fn(&Path) -> Option<&str>) -> PathIndex {
    let mut index: PathIndex = HashMap::new();
    for path in walk_files(root) {
        if let Some(name) = key(&path) {
            index.entry(name.to_owned()).or_default().push(path);
        }
    }
    index
}

fn file_name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

fn month(ts: i64) -> Option<String> {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format("%Y-%m").to_string())
}

fn uid_hash(uid: &str) -> String {
    format!("{:x}", md5::compute(uid.as_bytes()))
}

fn safe_name(s: &str, limit: usize) -> String {
    let mut name = String::new();
    let mut replacing = false;
    for c in s.chars() {
        if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '\u{4e00}'..='\u{9fff}') {
            name.push(c);
            replacing = false;
        } else if !replacing {
            name.push('_');
            replacing = true;
        }
    }
    let end = name
        .char_indices()
        .take(limit)
        .map(|(i, c)| i + c.len_utf8())
        .take_while(|&end| end <= 200)
        .last()
        .unwrap_or(0);
    name.truncate(end);
    if name.is_empty() {
        name.push('x');
    }
    name
}

fn file_label(title: &str) -> String {
    let label = safe_name(title, 60);
    // Keep the extension even if the display portion of a long name was truncated.
    if let Some((stem, ext)) = title.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 {
            let suffix = format!(".{}", safe_name(ext, 16));
            if !label.ends_with(&suffix) {
                return format!("{}{}", safe_name(stem, 60), suffix);
            }
        }
    }
    label
}

fn image_quality(path: &Path) -> u8 {
    let name = file_name(path).unwrap_or("");
    if name.ends_with("_h.dat") {
        0
    } else if name.ends_with("_t.dat") {
        2
    } else {
        1
    }
}

fn decode_image(raw: Vec<u8>, key: Option<([u8; 16], u8)>) -> Vec<u8> {
    if let Some((aes_key, xor)) = key {
        if raw.starts_with(V2) {
            return decode_v2(&raw, aes_key, xor).unwrap_or(raw);
        }
    }
    // Keep legacy and keyless DAT files untouched.
    raw
}

fn decode_v2(raw: &[u8], key: [u8; 16], xor: u8) -> Option<Vec<u8>> {
    let aes_len = u32::from_le_bytes(raw.get(6..10)?.try_into().ok()?) as usize;
    let xor_len = u32::from_le_bytes(raw.get(10..14)?.try_into().ok()?) as usize;
    let aes_end = HEADER_LEN.checked_add(aes_len)?;
    let xor_start = aes_end.checked_add(BLOCK_LEN)?;
    if !aes_len.is_multiple_of(BLOCK_LEN) || xor_start.checked_add(xor_len)? != raw.len() {
        return None;
    }
    let cipher = Aes128::new_from_slice(&key).ok()?;
    let mut data = Vec::with_capacity(aes_len + xor_len);
    for chunk in raw.get(HEADER_LEN..aes_end)?.as_chunks::<BLOCK_LEN>().0 {
        let mut block = Block::<Aes128>::default();
        block.copy_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        data.extend_from_slice(&block);
    }
    data.extend(raw.get(xor_start..)?.iter().map(|b| b ^ xor));
    Some(data)
}

fn image_extension(data: &[u8]) -> &'static str {
    if data.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else if data.starts_with(b"wxgf") {
        "wxgf"
    } else {
        "bin"
    }
}

fn wxgf_to_png(data: &[u8], out_dir: &Path, name: &str) -> Result<Option<u64>> {
    let Some(offset) = data.windows(4).position(|w| w == b"\0\0\0\x01") else {
        return Ok(None);
    };
    publish(out_dir, name, |file| {
        let Ok(mut child) = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "hevc", "-i", "pipe:0"])
            .args([
                "-frames:v",
                "1",
                "-c:v",
                "png",
                "-f",
                "image2pipe",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::from(file.try_clone()?))
            .stderr(Stdio::null())
            .spawn()
        else {
            return Ok(false);
        };
        if let Some(mut stdin) = child.stdin.take() {
            // ffmpeg may stop reading the stream once it has the first frame.
            let _ = stdin.write_all(&data[offset..]);
        }
        Ok(child.wait().context("wait for ffmpeg")?.success() && file.metadata()?.len() > 0)
    })
}

fn publish(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut File) -> Result<bool>,
) -> Result<Option<u64>> {
    let mut components = Path::new(name).components();
    ensure!(
        matches!(components.next(), Some(Component::Normal(n)) if n == name)
            && components.next().is_none(),
        "invalid archive media filename"
    );
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "media output directory must not be a symlink"
    );
    let mut file = NamedTempFile::new_in(dir).context("stage archived media")?;
    if !write(file.as_file_mut())? {
        return Ok(None);
    }
    let size = file.as_file().metadata()?.len();
    file.persist(dir.join(name))
        .context("publish archived media")?;
    Ok(Some(size))
}

fn saved(name: String, source: String, size: u64) -> MediaResult {
    MediaResult::Saved(Saved {
        path: format!("media/{name}"),
        source,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;

    #[test]
    fn v2_joins_aes_and_xor_without_the_separator() {
        let key = (*b"0123456789abcdef", 0x7d);
        let prefix = *b"\x89PNG\r\n\x1a\n12345678";
        let tail = b"rest of the picture";
        let mut block = Block::<Aes128>::default();
        block.copy_from_slice(&prefix);
        Aes128::new_from_slice(&key.0)
            .unwrap()
            .encrypt_block(&mut block);
        let mut raw = V2.to_vec();
        raw.extend(16_u32.to_le_bytes());
        raw.extend((tail.len() as u32).to_le_bytes());
        raw.push(1);
        raw.extend(block);
        raw.extend([0x42; 16]);
        raw.extend(tail.iter().map(|b| b ^ key.1));

        assert_eq!(decode_image(raw.clone(), None), raw);
        let image = decode_image(raw.clone(), Some(key));
        assert_eq!(image, [prefix.as_slice(), tail].concat());
        assert_eq!(image_extension(&image), "png");

        raw.pop();
        assert_eq!(decode_image(raw.clone(), Some(key)), raw);
        let legacy = b"\x07\x08V1\x08\x07old".to_vec();
        assert_eq!(decode_image(legacy.clone(), Some(key)), legacy);
    }

    #[test]
    fn image_candidates_prefer_quality_and_respect_the_search_scope() {
        let mut images = Images::default();
        for (name, dir, mtime) in [
            ("a_t.dat", "2026-02/Img", 999.0),
            ("a.dat", "2026-02/Img", 998.0),
            ("a_h.dat", "2026-01/Img", 997.0),
            ("b_h.dat", "2026-02/Img", 990.0),
            ("c_h.dat", "2026-02/Img", 980.0),
        ] {
            let index = images.paths.len();
            images.paths.push(Path::new(dir).join(name));
            images.names.entry(name.to_owned()).or_default().push(index);
            images.modified.push((mtime, index));
        }
        images.modified.reverse();

        let scope = Some(Path::new("2026-02/Img"));
        let candidates = images.candidates(1_000, scope, ["a", "a"].into_iter());
        assert_eq!(
            candidates,
            ["2026-02/Img/a.dat", "2026-02/Img/a_t.dat"].map(Path::new)
        );
        assert_eq!(
            images.candidates(1_000, None, ["a"].into_iter())[0],
            Path::new("2026-01/Img/a_h.dat")
        );
        assert_eq!(
            images.candidates(1_000, scope, ["missing"].into_iter()),
            [
                "2026-02/Img/b_h.dat",
                "2026-02/Img/a.dat",
                "2026-02/Img/a_t.dat"
            ]
            .map(Path::new)
        );
        assert!(images
            .candidates(1_180, scope, std::iter::empty())
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn indexed_file_copy_respects_size_and_cannot_follow_links() -> Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let ts = 1_767_312_000;
        let dir = root.join("msg/file").join(month(ts).unwrap());
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("notes.pdf"), b"abc")?;
        fs::write(dir.join("large.zip"), b"abcd")?;
        let outside = root.join("outside.txt");
        fs::write(&outside, b"untouched")?;
        symlink(fs::canonicalize(&outside)?, dir.join("link.txt"))?;

        let workdir = root.join("export");
        let media = Media::new(root, &workdir, None, 3)?;
        let uid = "Msg_0123456789abcdef0123456789abcdef:1";
        let dst = format!("media/{}_notes.pdf", uid_hash(uid));
        symlink(fs::canonicalize(&outside)?, workdir.join(&dst))?;
        let save = |uid, title| media.save(uid, "", ts, "file", "", title, b"");
        let MediaResult::Saved(item) = save(uid, "notes.pdf")? else {
            anyhow::bail!("indexed file not saved");
        };
        assert_eq!(item.path, dst);
        assert_eq!(item.size, 3);
        assert_eq!(fs::read(workdir.join(item.path))?, b"abc");
        assert_eq!(fs::read(&outside)?, b"untouched");
        assert!(matches!(
            save(uid, "large.zip")?,
            MediaResult::Skipped { .. }
        ));
        assert!(matches!(save(uid, "link.txt")?, MediaResult::Missing));
        assert!(matches!(
            save(uid, "../../../outside.txt")?,
            MediaResult::Missing
        ));
        Ok(())
    }
}
