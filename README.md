# wxarchive

将 macOS 版微信 4.x 的本地聊天记录归档为可全文搜索的 SQLite 数据库，并导出为 JSONL、Markdown 和离线网页。归档在本机完成。

最新尝试成功的环境：
 - 微信 mac 版 4.2.1.98
 - mac M1 笔记本
 - MacOS 27.2.1

## 项目由来

本项目受 [honghaifeng/wechat-archive](https://github.com/honghaifeng/wechat-archive) 启发。用原来的 Python 实现导出约 20 GB 的微信数据时，导出耗时太长，于是决定用 Rust 重写。

## 安装和运行

从 [GitHub Releases](https://github.com/honghaifeng/wechat-archive/releases/latest) 的 **Assets** 下载 `wxarchive-macos-arm64`。这是 Apple Silicon（M 系列）Mac 的独立可执行文件，无需安装 Rust/Cargo，不支持 Intel Mac。

```bash
mkdir -p "$HOME/.local/bin"
install -m 755 "$HOME/Downloads/wxarchive-macos-arm64" "$HOME/.local/bin/wxarchive"
export PATH="$HOME/.local/bin:$PATH"

wxarchive doctor
wxarchive run
open wxarchive_data/index.html
```

如果下载到了其他目录，请替换命令中的下载路径。要在新终端中直接使用 `wxarchive`，可把上面的 `export` 行加入 shell 配置，或使用 `"$HOME/.local/bin/wxarchive"`。

首次采集数据库密钥仍需要 Xcode Command Line Tools（`xcode-select --install`）提供的 LLDB，并且系统须允许 LLDB 附加微信。需要采集时，`run` 默认会重启微信。已有有效的 `keys.json` 时，可以用 `wxarchive run --no-capture` 更新归档，不尝试采集。

## 命令

| 命令 | 用途 |
|---|---|
| `wxarchive doctor` | 检查客户端、调试环境、密钥和归档状态 |
| `wxarchive run` | 复用或采集密钥，解密后再归档和导出 |
| `wxarchive key --seconds 60` | 采集并验证数据库密钥；默认重启微信 |
| `wxarchive decrypt` | 用缓存密钥解密数据库，不重新采集 |
| `wxarchive export` | 从已解密的数据库更新归档，不重新解密 |
| `wxarchive search 关键词 --limit 30` | 搜索已归档消息 |
| `wxarchive list` | 列出已归档会话 |

- `--workdir DIR`（或 `-w DIR`）指定工作目录；未设置时使用 `WXARCHIVE_DIR`，再回退到 `./wxarchive_data`。
- `--wxid ID` 指定微信账号；不指定时自动选择。
- `run`、`decrypt` 和 `export` 都支持 `--jobs N`，默认使用本机可用逻辑核数。
- `run` 和 `export` 的 `--max-media-mb N` 默认是 50 MiB。超过上限的文件和视频不复制，原始路径保留在归档库里。
- `key` 和 `run` 支持 `--no-restart`，只附加到已运行的微信；可能错过启动时的派生调用。

例如，已有解密库时可以直接执行：

```bash
wxarchive --workdir ./wxarchive_data export --jobs 8
```

## 输出和限制

| 文件 | 内容 |
|---|---|
| `archive.db` | 完整归档、会话和全文索引 |
| `export.jsonl` | 完整消息，每行一条 |
| `chats.md` | 按会话整理的消息 |
| `index.html` | 离线浏览最近 4,000 条；图片和视频引用同目录下的 `media/` |
| `decrypted/` | 解密后的数据库分片 |
| `keys.json` | 本地密钥缓存，权限为 `600` |

取密钥目前仅支持 Apple Silicon 上的 macOS，且需要系统允许 LLDB 附加微信。程序不会修改系统安全设置。解密只处理 `.db` 主库，不回放 `-wal`。媒体只能从本地缓存获取；缺少媒体密钥时，加密图片无法预览。`wxgf` 图片需可用的 `ffmpeg` 才能尝试转成 PNG。

数字编号的消息分片解密失败时，`run` 会停止，不会继续导出；已成功解密的分片可能已经更新。普通增量导出只导入新消息，不会重新处理已归档消息的媒体。网页搜索只过滤内嵌的预览内容；搜索完整归档请用 `wxarchive search`。

### 增量归档与备份

**增量归档以 `archive.db` 为准，不以 `decrypted/` 为准。** 同一个账号继续使用原工作目录。`run` 会先从微信本地数据库解密，再把新消息加入现有归档；`export` 则直接读取工作目录里已有的 `decrypted/`，不会重新解密。微信本地删除消息不会同步删除归档里的记录。

例如，第一次归档了 `a、b、c`，后来微信本地只剩 `c、d、e`。即使你清理了原工作目录下的 `decrypted/`，只要保留 `archive.db` 和 `media/`，再次对同一账号、同一目录运行 `run` 就会重新生成 `decrypted/`，不会清空归档或覆盖已有消息。归档保留 `a、b`，跳过已存在的 `c`（如果 UID 未变），再加入 `d、e`，最终得到 `a、b、c、d、e`。正常更新不必先删除 `decrypted/`；如果它已经被清理，请用 `run`，不要直接用 `export`。

已有有效缓存密钥时，可以运行：

```bash
wxarchive --workdir ./wxarchive_data run --no-capture
```

导出结束后，把 `archive.db` 和 `media/` 一起备份，恢复时放回同一个工作目录：

- `archive.db` 是增量归档的底库。丢失后，已经不在微信本地或旧解密库里的消息无法靠重新导出找回。
- `media/` 保存已经复制出的图片、视频和附件。删除它不影响聊天文字，但归档中的附件链接会失效；如果原件也已清理，就无法重新导出。
- `export.jsonl`、`chats.md` 和 `index.html` 是生成物。用保留的底库再次成功导出时会重新生成，不能替代底库。

引用回复的正文保存在 `text`，被引用者的显示名和内容保存在 `quoted`。文字引用保留原文；引用另一条回复或应用消息时优先显示标题；图片、语音、名片、视频、表情和位置显示对应的类型标签，而不是整段 XML。增量导出不会修复旧归档中的引用。要重建，请把原工作目录下的 `decrypted/` 复制到一个新的空工作目录，用新版 `wxarchive --workdir 新目录 --wxid 原账号ID export` 重新导出。重建只能恢复解密库中仍然存在的消息，且会重新处理媒体；如果旧归档里还有解密库中已不存在的消息，不要用新库覆盖旧归档。

旧版 `keys.json` 和 `archive.db` 可以继续使用。每个账号请使用独立工作目录，即使还没有生成 `archive.db`；不要同时向同一个工作目录运行多个任务。仅归档你有权访问的数据，不要提交或公开上传密钥、解密库、媒体和导出文件。预览不需要联网，点击消息中的外部链接会打开相应网站。

## 开发环境

从源码构建需要当前稳定版 Rust/Cargo 和 Xcode Command Line Tools（`xcode-select --install`）。在仓库根目录执行：

```bash
cargo build --locked --release
cargo run --locked --release -- doctor
```

根目录是标准 Cargo 项目。`src/cli.rs` 负责命令行，`account.rs`、`key.rs`、`decrypt.rs` 分别负责账号发现、密钥采集和数据库解密；`export.rs`、`message.rs`、`media.rs`、`output.rs` 负责归档与导出。数据库 schema 和网页模板在 `src/assets/`，CLI 回归测试在 `src/tests/`。

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

测试使用合成数据和临时目录，不读取本机微信账号、密钥或聊天记录。

发布 GitHub Release（不是仅推送 tag）后，GitHub Actions 会从该 Release 对应的提交构建 `wxarchive-macos-arm64` 并上传到同一个 Release。

## 许可证

项目源码采用 [MIT 许可证](LICENSE)。该许可证不覆盖微信客户端或归档中的聊天、媒体等内容。
