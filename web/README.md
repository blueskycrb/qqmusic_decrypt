# qqmusic-web

QQ 音乐加密文件（`.mflac` / `.mgg`）解密网页版：批量上传、纯算法解密、单个下载或一键打包 ZIP。

与仓库根目录的 Frida 版 CLI 不同，这个服务**不需要安装 QQ 音乐客户端**，可以直接跑在 Linux 服务器 / Docker 容器里。

## 一键部署（推荐）

在服务器上执行（需要 Docker，建议 root 或已加入 docker 组）：

```bash
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | bash
```

脚本会自动完成：

1. 检查 Docker 环境
2. 优先拉取预构建镜像 `ghcr.io/blueskycrb/qqmusic-decrypt-web:latest`
3. 如果拉取失败（例如镜像不可访问），自动下载源码并在服务器上本地构建
4. 创建数据卷、启动容器并做健康检查，最后打印访问地址

部署完成后浏览器打开 `http://<服务器IP>:38880` 即可使用。

### 自定义端口 / 目录

```bash
# 换端口
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | PORT=18888 bash

# 数据目录改为宿主机路径
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | DATA_DIR=/opt/qqmusic-data bash

# 强制从源码构建（不拉镜像）
curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | MODE=build bash
```

重复执行同一条命令即可升级 / 重建容器，数据卷会保留。

### 直接用预构建镜像（不跑脚本）

```bash
docker run -d --name qqmusic-web --restart unless-stopped \
  -p 38880:8080 -v qqmusic-web-data:/data \
  ghcr.io/blueskycrb/qqmusic-decrypt-web:latest
```

### 用 docker compose 从本地源码构建

```bash
cd web
docker compose up -d --build
```

## 原理

直接实现 QMC2 流密码（短密钥 Map / 长密钥 RC4）与腾讯 TEA 密钥解析：

- V1 尾部：文件末尾 4 字节（小端）为 ekey 文本长度，ekey 在文件内
- QTag 尾部：文件末尾为 `payload_size(be32) + "QTag"`，payload 以 `ekey,song_id,...` 开头
- musicex 尾部（QQ 音乐 ≥ 19.57）：密钥不内嵌，需要在页面「高级选项」填写 ekey

解密结果会校验文件头（`fLaC` / `OggS`），ekey 不匹配时直接报错，不会输出损坏文件。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PORT` | `38880` | 对外监听端口（deploy.sh 默认值，被占用会自动顺延） |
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

## 常用运维命令

```bash
docker logs -f qqmusic-web          # 查看日志
docker stop qqmusic-web             # 停止
docker rm -f qqmusic-web            # 删除容器（数据卷保留）
docker volume rm qqmusic-web-data   # 清理数据卷
```

## 本地开发

```bash
cargo test
cargo run --release
```

## 注意

- 输出目录中的文件按任务保留 `JOB_TTL_MINUTES` 分钟，到期后由后台任务清理。
- 反向代理（Nginx / Caddy）部署时请放宽请求体大小限制，例如 Nginx 设置 `client_max_body_size 1024m;`。
- 内网服务器若无法访问 GitHub / Docker Hub / crates.io，可在外网机器执行 `docker build -t qqmusic-web:local web` 后 `docker save` 导入内网，再 `docker run`。
- 本项目仅供个人学习与已购音乐格式转换使用，请勿分发受版权保护的内容。
