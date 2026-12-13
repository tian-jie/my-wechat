use crate::decrypt;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(50);
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const DETACH_TIMEOUT: Duration = Duration::from_secs(10);
const BREAKPOINT: &str = "CCKeyDerivationPBKDF";

pub(crate) struct Config {
    pub app: Option<PathBuf>,
    pub message_db: PathBuf,
    pub seconds: u64,
    pub restart: bool,
}

pub(crate) struct MatchedKey {
    pub key: [u8; 32],
    pub rounds: u32,
}

fn wechat_pid() -> Result<Option<u32>> {
    let output = Command::new("/usr/bin/pgrep")
        .args(["-f", "/MacOS/(WeChat|Weixin)$"])
        .output()
        .context("无法查找微信进程")?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        bail!("查找微信进程失败：{}", output.status);
    }
    let pids = String::from_utf8(output.stdout)?;
    let mut pids = pids.lines();
    let pid = pids.next().context("没有收到微信进程号")?.parse()?;
    if pids.next().is_some() {
        bail!("有多个微信进程，无法唯一选择要附加的客户端");
    }
    Ok(Some(pid))
}

fn start_target(config: &Config) -> Result<u32> {
    let pid = wechat_pid()?;
    if !config.restart {
        return pid.context("微信未运行；请打开微信，或不带 --no-restart 运行");
    }

    let app = config.app.as_deref().unwrap_or_else(|| Path::new("WeChat"));
    if let Some(pid) = pid {
        eprintln!("[1/4] 退出微信…");
        let quit = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "with timeout of 5 seconds\n tell application \"WeChat\" to quit\nend timeout",
            ])
            .output()
            .context("无法请求微信退出")?;
        if !quit.status.success() && wechat_pid()? == Some(pid) {
            eprintln!("  微信未接受自动退出请求，向当前微信进程发送终止信号。");
            if !send_signal("TERM", pid)? && wechat_pid()? == Some(pid) {
                bail!("微信未能自动退出；请手动退出后重试");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while wechat_pid()?.is_some() {
            if Instant::now() >= deadline {
                bail!("微信未在 20 秒内退出；请手动退出后重试");
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
    eprintln!("[2/4] 启动微信…");
    if !Command::new("/usr/bin/open")
        .arg("-a")
        .arg(app)
        .status()?
        .success()
    {
        bail!("微信没能启动");
    }
    let deadline = Instant::now() + SETUP_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(pid) = wechat_pid()? {
            return Ok(pid);
        }
        thread::sleep(TICK);
    }
    bail!("没有找到启动后的微信进程");
}

fn send_signal(signal: &str, pid: u32) -> Result<bool> {
    Ok(Command::new("/bin/kill")
        .args(["-s", signal, &pid.to_string()])
        .stderr(Stdio::null())
        .status()?
        .success())
}

fn lldb_path() -> Result<PathBuf> {
    let output = Command::new("/usr/bin/xcrun")
        .args(["--find", "lldb"])
        .output()?;
    if !output.status.success() {
        bail!("找不到 LLDB，请先安装 Xcode Command Line Tools");
    }
    let path = PathBuf::from(String::from_utf8(output.stdout)?.trim());
    if !path.is_file() {
        bail!("xcrun 未返回可用的 LLDB 程序");
    }
    Ok(path)
}

fn quote_lldb(arg: &str) -> String {
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
}

struct Trace {
    reader: File,
    bytes: Vec<u8>,
    pid: u32,
}

impl Trace {
    fn refresh(&mut self) -> Result<()> {
        self.reader.read_to_end(&mut self.bytes)?;
        Ok(())
    }

    fn states(&self) -> impl Iterator<Item = &str> {
        let prefix = format!("Process {} ", self.pid);
        self.bytes
            .split(|byte| *byte == b'\n')
            .filter_map(move |line| std::str::from_utf8(line).ok()?.trim().strip_prefix(&prefix))
    }

    fn resumed(&self) -> bool {
        self.states().any(|state| state.starts_with("resuming"))
    }

    fn ended(&self) -> bool {
        self.states()
            .any(|state| state.starts_with("detached") || state.starts_with("exited"))
    }

    fn stopped_after_resume(&self) -> bool {
        self.states()
            .skip_while(|state| !state.starts_with("resuming"))
            .any(|state| state.starts_with("stopped"))
    }

    fn locations(&self) -> Option<usize> {
        String::from_utf8_lossy(&self.bytes)
            .lines()
            .find_map(|line| {
                let (_, count) = line.split_once("locations = ")?;
                count
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse()
                    .ok()
            })
    }

    fn hits(&self) -> Option<usize> {
        String::from_utf8_lossy(&self.bytes)
            .lines()
            .find_map(|line| {
                let (_, count) = line.split_once("hit count = ")?;
                count
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse()
                    .ok()
            })
    }
}

fn observe(child: &mut Child, trace: &mut Trace, window: Duration) -> Result<Duration> {
    let setup_deadline = Instant::now() + SETUP_TIMEOUT;
    let began = loop {
        trace.refresh()?;
        if trace.resumed() {
            break Instant::now();
        }
        if let Some(status) = child.try_wait()? {
            bail!("LLDB 在恢复微信前退出：{status}");
        }
        if Instant::now() >= setup_deadline {
            bail!("LLDB 未在 30 秒内完成附加并恢复微信");
        }
        thread::sleep(TICK);
    };
    while began.elapsed() < window {
        trace.refresh()?;
        if trace.stopped_after_resume() || trace.ended() || child.try_wait()?.is_some() {
            eprintln!("  微信进程在观察窗口结束前停止或退出。");
            break;
        }
        thread::sleep(TICK);
    }
    Ok(began.elapsed())
}

fn detach(child: &mut Child, trace: &mut Trace) -> Result<()> {
    trace.refresh()?;
    if child.try_wait()?.is_none() {
        if trace.resumed() && !trace.stopped_after_resume() && !trace.ended() {
            // Interrupt only the LLDB child so its native command loop can detach the target.
            if !send_signal("INT", child.id())? && child.try_wait()?.is_none() {
                bail!("无法中断 LLDB 以分离微信");
            }
        }
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(b"breakpoint list 1\nprocess detach\nquit\n")?;
        }
    }
    let deadline = Instant::now() + DETACH_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            trace.refresh()?;
            if !status.success() {
                bail!("LLDB 异常退出：{status}");
            }
            if !trace.ended() {
                bail!("LLDB 未确认目标进程已分离或退出");
            }
            return Ok(());
        }
        thread::sleep(TICK);
    }
    bail!("LLDB 未在 10 秒内完成分离");
}

fn capture(lldb: &Path, pid: u32, window: Duration) -> Result<Vec<[u8; 32]>> {
    let scratch = tempfile::tempdir()?;
    let candidates = scratch.path().join("candidates");
    let trace_path = scratch.path().join("trace");
    let trace_file = File::create(&trace_path)?;
    let mut trace = Trace {
        reader: File::open(trace_path)?,
        bytes: Vec::new(),
        pid,
    };
    let path = candidates.to_str().context("LLDB 临时路径不是 UTF-8")?;
    let memory = format!(
        "memory read --binary --append-outfile --outfile {} --size 1 --count 32 $x1",
        quote_lldb(path)
    );
    let mut child = Command::new(lldb)
        .args(["-x", "--no-use-colors", "-p", &pid.to_string()])
        .args(["-o", "settings set interpreter.prompt-on-quit false"])
        .args([
            "-o",
            &format!("breakpoint set --name {BREAKPOINT} --condition \"$x2 == 32 && $x1 != 0\""),
        ])
        .args([
            "-o",
            &format!("breakpoint command add -o {} 1", quote_lldb(&memory)),
        ])
        .args(["-o", "breakpoint modify --auto-continue true 1"])
        .stdin(Stdio::piped())
        .stdout(trace_file.try_clone()?)
        .stderr(trace_file)
        .spawn()
        .context("无法启动 LLDB")?;

    // Interactive continue flushes the resume event and accepts the interrupt used for detach.
    let observed = child
        .stdin
        .as_mut()
        .context("无法连接 LLDB 命令流")
        .and_then(|stdin| stdin.write_all(b"continue\n").context("无法恢复微信进程"))
        .and_then(|()| observe(&mut child, &mut trace, window));
    let detached = detach(&mut child, &mut trace);
    if detached.is_err() && child.try_wait()?.is_none() {
        child.kill().context("无法结束未响应的 LLDB 子进程")?;
        child.wait().context("无法回收 LLDB 子进程")?;
    }
    let elapsed = observed?;
    detached?;
    eprintln!(
        "  LLDB 观察 {:.1}s; 断点位置数={}，命中次数={}",
        elapsed.as_secs_f64(),
        trace
            .locations()
            .map_or_else(|| "未知".into(), |n| n.to_string()),
        trace
            .hits()
            .map_or_else(|| "未知".into(), |n| n.to_string())
    );
    let bytes = match fs::read(candidates) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).context("读取 LLDB 候选失败"),
    };
    let (keys, tail) = bytes.as_chunks::<32>();
    if !tail.is_empty() {
        bail!("LLDB 候选数据不完整");
    }
    let mut seen = HashSet::new();
    Ok(keys
        .iter()
        .copied()
        .filter(|key| seen.insert(*key))
        .collect())
}

pub(crate) fn run(config: Config) -> Result<MatchedKey> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        bail!("原生取密钥目前仅支持 Apple Silicon 上的 macOS");
    }
    if config.seconds == 0 {
        bail!("观察秒数必须大于 0");
    }
    let lldb = lldb_path()?;
    let mut page = [0; decrypt::PAGE];
    File::open(&config.message_db)
        .and_then(|mut db| db.read_exact(&mut page))
        .context("无法读取用于验证密钥的主消息库首页")?;
    let pid = start_target(&config)?;
    eprintln!("[3/4] 附加微信并观察 {} 秒…", config.seconds);
    let keys = capture(&lldb, pid, Duration::from_secs(config.seconds))?;
    eprintln!("[4/4] 收到 {} 个候选，验证中…", keys.len());
    let candidate = keys.par_iter().find_map_first(|key| {
        [256_000, 64_000, 4_000]
            .into_iter()
            .find(|&rounds| decrypt::matches_key(page, key, rounds))
            .map(|rounds| MatchedKey { key: *key, rounds })
    });
    let matched = candidate.context("没有候选通过消息库首页验证")?;
    eprintln!("  候选已通过验证（KDF 轮数 {}）", matched.rounds);
    Ok(matched)
}
