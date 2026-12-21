# qqmusic-web

QQ 音乐加密文件（`.mflac` / `.mgg`）解密网页版：批量上传、纯算法解密、单个下载或一键打包 ZIP。

与仓库根目录的 Frida 版 CLI 不同，这个服务**不需要安装 QQ 音乐客户端**，可以直接跑在 Linux Docker 容器里。

## 原理

直接实现 QMC2 流密码（短密钥 Map / 长密钥 RC4）与腾讯 TEA 密钥解析：

- V1 尾部：文件末尾 4 字节（小端）为 ekey 文本长度，ekey 在文件内
- QTag 尾部：文件末尾为 `payload_size(be32) + "QTag"`，payload 以 `ekey,song_id,...` 开头
- musicex 尾部（QQ 音乐 ≥ 19.57）：密钥不内嵌，需要在页面「高级选项」填写 ekey

解密结果会校验文件头（`fLaC` / `OggS`），ekey 不匹配时直接报错，不会输出损坏文件。

## 快速开始

```bash
cd web
docker compose up -d --build
# 浏览器打开 http://localhost:8080
```

或者不用 compose：

```bash
docker build -t qqmusic-web .
docker run -d --name qqmusic-web -p 8080:8080 -v qqmusic-data:/data qqmusic-web
```

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PORT` | `8080` | 监听端口 |
| `BIND_ADDR` | `0.0.0.0` | 监听地址 |
| `DATA_DIR` | `/data` | 任务与输出文件存放目录（容器内） |
| `MAX_FILE_MB` | `500` | 单个上传文件大小上限（MB） |
| `MAX_REQUEST_MB` | `1024` | 单次请求总大小上限（MB） |
| `JOB_TTL_MINUTES` | `60` | 任务结果保留时间（分钟），到期自动清理 |
| `MAX_CONCURRENCY` | `2` | 同时进行的解密任务数 |

## 接口

- `GET /` 网页界面
- `GET /api/health` 健康检查
- `POST /api/decrypt` `multipart/form-data`：`files`（可多个）+ 可选 `ekey`
- `GET /api/download/{job_id}/{index}` 下载单个文件
- `GET /api/download/{job_id}/archive.zip` 打包下载全部成功文件

## 本地开发

```bash
cargo test
cargo run --release
```

## 注意

- 输出目录中的文件按任务保留 `JOB_TTL_MINUTES` 分钟，到期后由后台任务清理。
- 反向代理（Nginx / Caddy）部署时请放宽请求体大小限制，例如 Nginx 设置 `client_max_body_size 1024m;`。
- 本项目仅供个人学习与已购音乐格式转换使用，请勿分发受版权保护的内容。
