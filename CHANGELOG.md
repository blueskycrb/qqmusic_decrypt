# 1.2.2
#### Fixes
- `web/deploy.sh` 默认对外端口由 `8080` 改为冷门端口 `38880`，避免与常见服务冲突（容器内仍监听 8080）
- 端口被占用时不再直接失败：启动前探测并自动顺延到下一个空闲端口，`docker run` 报 `port is already allocated` 时也会自动换端口重试，并提示实际使用的端口
- `web/docker-compose.yml` 宿主机端口同步改为 `38880`

# 1.2.1
#### Features
- 新增 `web/deploy.sh` 一键部署脚本：自动检查 Docker、优先拉取预构建镜像、失败时自动下载源码构建、启动容器并做健康检查，支持 `PORT` / `DATA_DIR` / `MODE` 等环境变量
- 新增 `docker-publish` 工作流：master 与 tag 自动构建并推送多平台镜像到 GHCR（`ghcr.io/blueskycrb/qqmusic-decrypt-web`）
- README 增加内网服务器一键部署说明与运维命令

# 1.2.0
#### Features
- 新增 `web/` 网页版服务：纯算法实现 QMC2 解密（短密钥 Map / 长密钥 RC4 + 腾讯 TEA 密钥解析），不依赖 QQ 音乐客户端，可直接部署在 Linux Docker
- 网页端支持批量上传 `.mflac` / `.mgg` 等文件、单文件下载与一键打包 ZIP 下载
- 支持 V1 / QTag 内嵌密钥尾部自动识别；musicex 尾部可在页面「高级选项」填写 ekey 解密
- 解密后校验文件头（`fLaC` / `OggS`），ekey 不匹配或文件损坏时给出明确错误
- 提供 `web/Dockerfile` 与 `web/docker-compose.yml`，一条命令完成容器化部署
- CI 新增 web 单元测试与 Docker 镜像构建验证

# 1.1.0
#### Features
- 支持自定义 QQ 音乐下载目录（`--dir`，可重复指定）与输出目录（`--output`）
- 递归扫描子目录并在输出目录保持相对路径结构，可通过 `--no-recursive` 关闭
- 新增 `--overwrite`、`--dry-run`、`--pid` 参数与完整 `--help`
- 分块流式解密（默认 4 MB/块），避免大文件一次性读入内存
- 校验 `Open` / `GetSize` / `Read` 返回值与输出字节数，失败自动清理临时文件并继续处理其余文件
- 进程匹配优先精确匹配 `QQMusic.exe`，过滤 helper / crash / service 等辅助进程
- 兼容 Frida 17：改用 `Process.getModuleByName(...).findExportByName(...)`
- 升级 `frida` 依赖到 0.17，移除脚本文件开头的 UTF-8 BOM
- 新增单元测试与 CI 工作流

# 0.1.0
#### Features
第一次提交
