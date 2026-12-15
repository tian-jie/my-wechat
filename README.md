# wxarchive

将 macOS 版微信 4.x 的本地聊天记录归档为可全文搜索的 SQLite 数据库，并导出为 JSONL、Markdown 和离线网页。归档在本机完成。

阅读本 readme，有任何疑问，请在 issues 里留言。

最新尝试成功的环境：
 - 微信 mac 版 4.2.1.98
 - mac M1 笔记本
 - MacOS 27.2.1

特别注意：本项目只支持 Mac Apple Silicon 笔记本（苹果 M 系列笔记本），不支持 Apple Intel 系列的笔记本。

## 项目由来

本项目受 [honghaifeng/wechat-archive](https://github.com/honghaifeng/wechat-archive) 启发。用原来的 Python 实现导出约 20 GB 的微信数据时，导出耗时太长，于是决定用 Rust 重写。

## 最简单的用法 （第一次用）
1. 关闭 SIP。 （如果已经关闭了，就直接跳到步骤 2）
  - 重启进入恢复模式 (参考 https://zhuanlan.zhihu.com/p/679621857 )
    - 关机
    - 长按电源键，不要松开，大概半分钟到 1 分钟，一直到提示正在进入恢复模式的时候，再松开。否则会正常进入操作系统
  - 选择选项，进入（不是硬盘）
  - 进入到下一个界面后，界面上的都不要点。到左上角，找到菜单栏，挨个点开，找到 终端，或者 Terminal，点开
  - 输入命令 csrutil disable (前后有空格没事，中间那个空格不能少)
  - 如果提示 [y/n] 输入 y 回车。如果需要输入密码，输入 mac 正常启动时需要输入的密码。
  - 然后会执行关闭 sip，等到再出现 xxx #，注意这个 #，出现这个，说明完事了，就可以重启了。输入 reboot 回车，或者左上角苹果点开后选重启。
2. 同步微信聊天记录到 mac 上
  - 启动 mac，进入系统后，打开微信，登录。
  - 用手机微信打开 【我】-->【设置】-->【聊天记录管理】-->【导入与导出】-->【导出到另一台手机或平板】，点开始，把手机上的微信聊天记录都同步到 mac 电脑上。这个很花时间，耐心一点。
3. 解密微信聊天记录数据，导出非加密版
  - 在 terminal 运行下面的安装命令；需要权限时脚本会提示输入 Mac 密码。不要在 `curl` 前添加 `sudo`。
  ```bash
  curl -fsSL https://github.com/tian-jie/my-wechat/releases/latest/download/install.sh | sh
  ```
  - 打开 terminal，运行命令
  ```
  wxarchive run
  ```
  - 特别注意：这个命令执行的时候，会自动关闭微信，然后再次打开，你需要手动在 mac 上登录微信。（这一步的目的是，在微信启动的时候，从内存里把微信聊天记录都加密密码给抓出来，只有这个时机可以抓到）
  - 大约 45 秒后，会提示解密成功，后续就开始做两步
    - 解密数据库，导出成 sqlite db 文件。这个挺快，几秒或者十几秒就完事
    - 挨个解密所有的图片、视频。这个很慢。本程序做过特别的优化，实际情况是 120 万聊天记录，13 万图片+视频，大概几分钟。
    - 完成后，解密数据保存在你运行 wxarchive 程序的目录下，有一个 wxarchive_data 目录，里面有
      - 前 4000 条记录的 html 文件，直接打开就可以看，但只有 4000 条记录
      - jsonl 文件，每一句话一条记录，都存在这里面，文件极大，不带图像、视频
      - chat.md 文件，每一句话一条记录，文件极大，不带图像、视频
      - archive.db 数据库文件，聊天记录都在这里，以数据库方式存储
      - media 目录，图片、视频解密的都在这里。

至此，微信聊天记录解密导出全部完成。你可以愉快的删掉你手机上的所有聊天记录，清空微信的几十 G 的容量，给手机减负了。至于怎么查看？你可以去参考参考 wechat-viewer 项目，专门针对 db+media，开发了一套微信历史聊天记录浏览程序。
最后，别忘了把 SIP 再打开，参考 https://zhuanlan.zhihu.com/p/679621857 

## 如何增量更新
如果之前已经导出一次了，后续再要往里补充，怎么办呢？
先说最关键的：上次导出的 archive.db 和 media 目录，不要删除，keys.json 文件也尽量留着。这样下次再导出，有密码了，就不用重启微信了。

再次导出，一定要注意，这次的 wxarchive 执行目录，一定要是上次的目录一致，或者是在 wxarchive_data 这个目录的上一层，确保 wxarchive_data 里面有上次的 archive.db 文件和 media 目录。

重复上面第一次导出步骤的 2、3，就得到了“增加了增量”的全量微信聊天记录。
第二次会非常快，软件会扫描已经解密的图片和视频，只再次解密新增的，之前的就不再解密了。

## 具体执行效果
我是因为用其他软件速度特别慢，才自己写了一套的。以下是运行日志，可以看到速度很快。
我的电脑是 Mac M1 pro 16G 内存。在苹果 M 系列里属于垫底的。

简单说明：第一步等待 45 秒
第二步解密 28 个库，不到 3 秒
第三步导出消息，包括上面说的几种(chat.md, jsonl, db, media)，一共不到 1 分 30 秒。下面的明细详细记录了时间、数据量。

```
tianjie@3c0630025513 wechat-archive % wxarchive run
SIP 状态：System Integrity Protection status: disabled.（仅供诊断）
[1/4] 退出微信…
  微信未接受自动退出请求，向当前微信进程发送终止信号。
[2/4] 启动微信…
[3/4] 附加微信并观察 45 秒…
  LLDB 观察 45.0s; 断点位置数=1，命中次数=151
[4/4] 收到 38 个候选，验证中…
  候选已通过验证（KDF 轮数 256000）
已保存到 /Users/tianjie/workspaces/wechat-archive/wxarchive_data/keys.json（权限 600）
Rust 解密：28 个库，8 个处理线程
  ok   bizchat/bizchat.db                             28672 B
  ok   chatbot/chatbot_message.db                    102400 B
  ok   contact/contact.db                           9379840 B
  ok   contact/contact_fts.db                       3538944 B
  ok   emoticon/emoticon.db                          434176 B
  ok   favorite/favorite.db                         2895872 B
  ok   favorite/favorite_fts.db                      598016 B
  ok   general/general.db                           6053888 B
  ok   hardlink/hardlink.db                           98304 B
  ok   head_image/head_image.db                     1646592 B
  ok   message/biz_message_0.db                     2842624 B
  ok   message/media_0.db                         202133504 B
  ok   message/message_0.db                         8425472 B
  ok   message/message_1.db                       140304384 B
  ok   message/message_2.db                       250126336 B
  ok   message/message_3.db                       122843136 B
  ok   message/message_4.db                       109940736 B
  ok   message/message_5.db                        43798528 B
  ok   message/message_6.db                        20480000 B
  ok   message/message_7.db                        11563008 B
  ok   message/message_fts.db                     216018944 B
  ok   message/message_resource.db                 67014656 B
  ok   message/weclaw.db                               4096 B
  ok   migrate/unspportmsg.db                         61440 B
  ok   session/session.db                            356352 B
  ok   sns/sns.db                                    131072 B
  ok   solitaire/solitaire.db                         28672 B
  ok   third_app_icon/third_app_icon.db               12288 B
解密完成：28 个成功，0 个失败，0 个跳过
Rust 导出：8 个消息分片，8 个处理线程
开始导入 message_0.db
  新增 12336，已存在 0，耗时 0.5s
开始导入 message_1.db
  新增 205524，已存在 0，耗时 9.7s
开始导入 message_2.db
  新增 456145，已存在 0，耗时 22.1s
开始导入 message_3.db
  新增 216353，已存在 0，耗时 14.5s
开始导入 message_4.db
  新增 219630，已存在 0，耗时 14.0s
开始导入 message_5.db
  新增 81186，已存在 0，耗时 6.2s
开始导入 message_6.db
  新增 40490，已存在 0，耗时 2.5s
开始导入 message_7.db
  新增 34887，已存在 0，耗时 1.9s
写出 JSONL、Markdown 和离线网页…
完成：共 1266551 条，新增 1266551 条，已存在 0 条；媒体命中 130645，缺失 45647，超限 11；耗时 83.2s
  并行处理 35.4s，SQLite/FTS 写入 32.1s，生成文件及提交 6.9s
导出目录：/Users/tianjie/workspaces/wechat-archive/wxarchive_data（archive.db、export.jsonl、chats.md、index.html）

tianjie@3c0630025513 wechat-archive % cd wxarchive_data 
tianjie@3c0630025513 wxarchive_data % ls -alh
total 4467976
drwxr-xr-x      9 tianjie  staff   288B Dec 15 19:41 .
drwxr-xr-x@    13 tianjie  staff   416B Dec 15 19:38 ..
-rw-r--r--      1 tianjie  staff   1.3G Dec 15 19:41 archive.db
-rw-------      1 tianjie  staff   184M Dec 15 19:41 chats.md
drwxr-xr-x     16 tianjie  staff   512B Dec 15 19:40 decrypted
-rw-------      1 tianjie  staff   611M Dec 15 19:41 export.jsonl
-rw-------      1 tianjie  staff   1.6M Dec 15 19:41 index.html
-rw-------      1 tianjie  staff   179B Dec 15 19:40 keys.json
drwxr-xr-x  65535 tianjie  staff   4.0M Dec 15 19:41 media

tianjie@3c0630025513 wxarchive_data % du -d 1 -h
1.2G    ./decrypted
 13G    ./media
 16G    .
```

## 安装和运行

一条命令即可下载并校验最新 Release，然后安装到 `/usr/local/bin/wxarchive`。不要在 `curl` 前添加 `sudo`；脚本只会在复制到系统目录时请求权限：

```bash
curl -fsSL https://github.com/tian-jie/my-wechat/releases/latest/download/install.sh | sh
```

安装脚本只支持 Apple Silicon（M 系列）Mac，并会自动校验下载文件的 SHA-256。需要向 `/usr/local/bin` 写入时会请求 `sudo`。安装后可直接运行：

```bash
wxarchive doctor
wxarchive run
open wxarchive_data/index.html
```

也可以从 [GitHub Releases](https://github.com/tian-jie/my-wechat/releases/latest) 下载独立可执行文件，无需安装 Rust/Cargo。安装到其他目录时可设置 `WXARCHIVE_INSTALL_DIR`；要安装指定版本，可设置 `WXARCHIVE_VERSION`：

```bash
WXARCHIVE_INSTALL_DIR="$HOME/.local/bin" \
  sh -c "$(curl -fsSL https://github.com/tian-jie/my-wechat/releases/latest/download/install.sh)"

WXARCHIVE_VERSION=0.1.0 \
  sh -c "$(curl -fsSL https://github.com/tian-jie/my-wechat/releases/latest/download/install.sh)"
```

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

发布 GitHub Release（不是仅推送 tag）后，GitHub Actions 会从该 Release 对应的提交构建 `wxarchive-macos-arm64`，并将安装脚本和 SHA-256 校验文件上传到同一个 Release。

## 许可证

项目源码采用 [MIT 许可证](LICENSE)。该许可证不覆盖微信客户端或归档中的聊天、媒体等内容。
