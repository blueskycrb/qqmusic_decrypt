# qqmusic_decrypt

解密 QQ 音乐下载的 `.mflac` / `.mgg` 文件：

- `.mflac` → `.flac`
- `.mgg` → `.ogg`

原理是使用 Frida 附加到正在运行的 QQ 音乐进程，调用 `QQMusicCommon.dll` 中 `EncAndDesMediaFile` 的内置解码器读取明文，再流式写入本地文件；项目本身不包含任何解密算法或密钥。

## 功能特性

- 自动查找 QQ 音乐进程（优先精确匹配 `QQMusic.exe`，跳过 helper / crash / service 等辅助进程）
- 自动扫描默认下载目录 `~/Music/VipSongsDownload`，也支持自定义目录
- 递归扫描子目录，并在输出目录中保持相对路径结构
- 分块流式解密（默认 4 MB/块），大文件不会一次性读入内存
- 校验 `Open` / `GetSize` / `Read` 返回值与最终字节数，失败自动清理临时文件并继续处理其余文件
- 兼容 Frida 16 / 17
- 支持 `--dry-run`、`--overwrite`、`--pid`、`--output` 等参数

## 使用方法

1. 打开并登录 QQ 音乐
2. 在 QQ 音乐中下载想要的歌曲
3. 从 [Releases](https://github.com/blueskycrb/qqmusic_decrypt/releases) 下载对应系统的压缩包并解压
   - Windows x64：`qqmusic_des-x86_64-pc-windows-msvc-windows-latest.zip`
   - Windows x86：`qqmusic_des-i686-pc-windows-msvc-windows-latest.zip`
4. 以管理员身份运行 `qqmusic_des`（Windows 下附加进程通常需要管理员权限），运行期间不要关闭 QQ 音乐

默认输出到当前目录的 `output/` 文件夹。

> 程序位数需要与 QQ 音乐进程位数一致：64 位客户端用 x64 版本，32 位客户端用 x86 版本。

### 命令行参数

```text
用法: qqmusic_des [OPTIONS]

Options:
  -d, --dir <PATH>       QQ 音乐下载目录，可重复指定（默认 ~/Music/VipSongsDownload）
  -o, --output <PATH>    输出目录（默认当前目录下的 output）
      --no-recursive     仅扫描顶层目录，不递归子目录
  -f, --overwrite        覆盖已存在的输出文件
      --dry-run          只列出将要处理的文件，不附加 QQ 音乐进程
      --pid <PID>        指定 QQ 音乐进程 PID（默认自动查找）
  -h, --help             打印帮助
  -V, --version          打印版本
```

### 常用示例

```bash
# 使用默认下载目录，输出到 ./output
qqmusic_des

# 自定义下载目录与输出目录
qqmusic_des --dir "D:/QQMusic/VipSongsDownload" --output "D:/Music/flac"

# 同时扫描多个目录
qqmusic_des -d "D:/QQMusic/VipSongsDownload" -d "E:/Backup/VipSongsDownload"

# 覆盖已有输出文件
qqmusic_des --overwrite

# 只预览将要处理的文件（不需要启动 QQ 音乐）
qqmusic_des --dry-run

# 自动匹配到多个进程时手动指定
qqmusic_des --pid 12345
```

## 常见问题

- **提示“未找到 QQ 音乐进程”**：请先启动并登录 QQ 音乐；若进程名不是 `QQMusic.exe`，可用 `--pid` 指定。
- **提示“无法附加到进程”**：尝试以管理员身份运行；并确认程序位数与 QQ 音乐进程一致。
- **找不到导出符号 / 脚本加载失败**：QQ 音乐版本更新可能改动了 `QQMusicCommon.dll` 的导出符号，需要更新 `hook_qq_music.js`。
- **下载目录不在默认位置**：使用 `--dir` 指定，或把目录拖拽到终端后复制路径。
- **提示“已存在，跳过”**：默认不覆盖已有文件，需要重新解密时加 `--overwrite`。

## 从源码构建

需要 Rust 1.85+（edition 2024）：

```bash
cargo build --release
cargo test
```

产物位于 `target/release/qqmusic_des`（Windows 为 `qqmusic_des.exe`）。

## 更新日志

见 [CHANGELOG.md](CHANGELOG.md)。

## 免责声明

本项目仅供个人学习、研究以及对已购买 / 已下载音乐进行格式转换使用。请勿用于分发受版权保护的内容，由此产生的一切后果由使用者自行承担。
