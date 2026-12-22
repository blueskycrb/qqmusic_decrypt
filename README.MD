# qqmusic_decrypt

解密 QQ 音乐下载的 `.mflac` / `.mgg` 文件：

- `.mflac` → `.flac`
- `.mgg` → `.ogg`

提供两种使用方式：

1. **命令行版（Windows）**：使用 Frida 附加到正在运行的 QQ 音乐进程，调用 `QQMusicCommon.dll` 中 `EncAndDesMediaFile` 的内置解码器读取明文。
2. **网页版（Docker）**：纯算法实现 QMC2 解密，不依赖 QQ 音乐客户端，支持批量上传与打包下载，可直接部署在 Linux 服务器。

## 功能特性

### 命令行版

- 自动查找 QQ 音乐进程（优先精确匹配 `QQMusic.exe`，跳过 helper / crash / service 等辅助进程）
- 自动扫描默认下载目录 `~/Music/VipSongsDownload`，也支持自定义目录
- 递归扫描子目录，并在输出目录中保持相对路径结构
- 分块流式解密（默认 4 MB/块），大文件不会一次性读入内存
- 校验 `Open` / `GetSize` / `Read` 返回值与最终字节数，失败自动清理临时文件并继续处理其余文件
- 兼容 Frida 16 / 17
- 支持 `--dry-run`、`--overwrite`、`--pid`、`--output` 等参数

### 网页版

- 浏览器批量上传 `.mflac` / `.mflac0` / `.mgg` / `.mgg0` / `.mgg1` / `.mggl` 等文件
- 自动识别 V1 / QTag 内嵌密钥尾部；musicex 尾部可在页面填写 ekey 解密
- 解密后校验文件头（`fLaC` / `OggS`），失败文件给出明确原因且不影响其他文件
- 单个下载或一键打包 ZIP 下载（ZIP 仅 Store，不重复压缩）
- 任务结果按 `JOB_TTL_MINUTES` 自动清理，支持并发限制与单文件 / 单请求大小限制
- 提供 Dockerfile 与 docker-compose.yml，一条命令部署

## 网页版（Docker 部署）

> 网页版不使用 Frida，因此**不需要安装 QQ 音乐**，可以跑在任意 Linux Docker 主机上。

### 一键部署（推荐）

在服务器上执行下面这一条命令即可（需要 Docker）：

```bash
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | bash
```

脚本会优先拉取预构建镜像 `ghcr.io/blueskycrb/qqmusic-decrypt-web:latest`，拉取失败时自动下载源码在服务器上构建，然后创建数据卷、启动容器并做健康检查。完成后浏览器打开 `http://<服务器IP>:38880` 即可使用。

```bash
# 换端口 / 指定宿主机数据目录 / 强制源码构建
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | PORT=18888 bash
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | DATA_DIR=/opt/qqmusic-data bash
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | MODE=build bash
```

重复执行同一条命令即可升级 / 重建容器，数据卷保留。

### 其他部署方式

直接用预构建镜像：

```bash
docker run -d --name qqmusic-web --restart unless-stopped \
  -p 38880:8080 -v qqmusic-web-data:/data \
  ghcr.io/blueskycrb/qqmusic-decrypt-web:latest
```

用 docker compose 从本地源码构建：

```bash
cd web
docker compose up -d --build
# 浏览器打开 http://localhost:38880
```

### 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PORT` | `38880` | 对外监听端口（deploy.sh 默认值，被占用会自动顺延） |
| `BIND_ADDR` | `0.0.0.0` | 监听地址 |
| `DATA_DIR` | `/data` | 任务与输出文件存放目录（容器内） |
| `MAX_FILE_MB` | `500` | 单个上传文件大小上限（MB） |
| `MAX_REQUEST_MB` | `1024` | 单次请求总大小上限（MB） |
| `JOB_TTL_MINUTES` | `60` | 任务结果保留时间（分钟），到期自动清理 |
| `MAX_CONCURRENCY` | `2` | 同时进行的解密任务数 |

### 接口

- `GET /` 网页界面
- `GET /api/health` 健康检查
- `POST /api/decrypt` `multipart/form-data`：`files`（可多个）+ 可选 `ekey`
- `GET /api/download/{job_id}/{index}` 下载单个文件
- `GET /api/download/{job_id}/archive.zip` 打包下载全部成功文件

### 关于 musicex

QQ 音乐 ≥ 19.57 下载的部分文件使用 `musicex` 尾部，密钥不再内嵌在文件里，需要把对应的 ekey 填到页面「高级选项」中；旧版客户端下载的 V1 / QTag 尾部文件无需填写，直接上传即可。

### 反向代理

用 Nginx / Caddy 暴露服务时请放宽请求体大小限制，例如 Nginx：

```nginx
client_max_body_size 1024m;
proxy_read_timeout 600s;
```

更多说明见 [web/README.md](web/README.md)。

## 命令行版使用方法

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
- **网页版提示 musicex 需要 ekey**：见上文「关于 musicex」。

## 从源码构建

需要 Rust 1.85+（edition 2024）：

```bash
# 命令行版
cargo build --release
cargo test

# 网页版
cd web
cargo build --release
cargo test
cargo run --release   # 默认监听 0.0.0.0:8080
```

命令行版产物位于 `target/release/qqmusic_des`（Windows 为 `qqmusic_des.exe`）。

## 更新日志

见 [CHANGELOG.md](CHANGELOG.md)。

## 免责声明

本项目仅供个人学习、研究以及对已购买 / 已下载音乐进行格式转换使用。请勿用于分发受版权保护的内容，由此产生的一切后果由使用者自行承担。
