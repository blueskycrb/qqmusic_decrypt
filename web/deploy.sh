#!/usr/bin/env bash
# QQ 音乐解密网页版 · 一键部署脚本
#
# 用法（任选其一）：
#   curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/blueskycrb/qqmusic_decrypt/master/web/deploy.sh | PORT=9000 bash
#   cd web && bash deploy.sh
#
# 可选环境变量：
#   PORT=8080                对外端口
#   CONTAINER=qqmusic-web    容器名
#   VOLUME=qqmusic-web-data  命名数据卷（默认使用命名卷）
#   DATA_DIR=/opt/qq-data    改为宿主机目录挂载（设置后忽略 VOLUME）
#   IMAGE=ghcr.io/blueskycrb/qqmusic-decrypt-web:latest  预构建镜像
#   MODE=auto|pull|build     auto=先拉镜像，失败则从源码构建（默认）
#   MAX_FILE_MB=500          单文件大小上限（MB）
#   MAX_REQUEST_MB=1024      单次请求大小上限（MB）
#   JOB_TTL_MINUTES=60       任务结果保留时间（分钟）
#   MAX_CONCURRENCY=2        并发解密任务数
#   REPO_BRANCH=master       源码构建时使用的分支

set -euo pipefail

IMAGE="${IMAGE:-ghcr.io/blueskycrb/qqmusic-decrypt-web:latest}"
CONTAINER="${CONTAINER:-qqmusic-web}"
PORT="${PORT:-8080}"
VOLUME="${VOLUME:-qqmusic-web-data}"
DATA_DIR="${DATA_DIR:-}"
MODE="${MODE:-auto}"
REPO_BRANCH="${REPO_BRANCH:-master}"
MAX_FILE_MB="${MAX_FILE_MB:-500}"
MAX_REQUEST_MB="${MAX_REQUEST_MB:-1024}"
JOB_TTL_MINUTES="${JOB_TTL_MINUTES:-60}"
MAX_CONCURRENCY="${MAX_CONCURRENCY:-2}"
LOCAL_IMAGE="qqmusic-web:local"

log()  { printf '%s\n' "[*] $*"; }
warn() { printf '%s\n' "[!] $*" >&2; }
die()  { printf '%s\n' "[x] $*" >&2; exit 1; }

TMP_DIR=""
cleanup() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR" 2>/dev/null || true
  fi
}
trap cleanup EXIT

need_docker() {
  command -v docker >/dev/null 2>&1 || die "未检测到 docker，请先安装 Docker Engine：https://docs.docker.com/engine/install/"
  if ! docker info >/dev/null 2>&1; then
    die "Docker 服务未运行，或当前用户没有权限。请用 root 运行，或执行：sudo bash deploy.sh（或把当前用户加入 docker 组）"
  fi
}

download() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 --connect-timeout 15 -o "$dest" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$dest" "$url"
  else
    die "需要 curl 或 wget 来下载源码"
  fi
}

script_dir() {
  if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
    (cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
  fi
}

build_from_source() {
  local context=""
  local sdir
  sdir="$(script_dir || true)"
  if [ -n "$sdir" ] && [ -f "$sdir/Dockerfile" ] && [ -f "$sdir/Cargo.toml" ]; then
    context="$sdir"
    log "使用本地源码构建镜像: $context"
  else
    local tmp
    tmp="$(mktemp -d)"
    TMP_DIR="$tmp"
    local archive="$tmp/repo.tar.gz"
    local url="https://github.com/blueskycrb/qqmusic_decrypt/archive/refs/heads/${REPO_BRANCH}.tar.gz"
    log "下载源码: $url"
    download "$url" "$archive" || die "源码下载失败，请检查服务器能否访问 GitHub，或改用预构建镜像 MODE=pull"
    if ! (cd "$tmp" && tar -xzf repo.tar.gz); then
      die "源码解压失败"
    fi
    context="$tmp/qqmusic_decrypt-${REPO_BRANCH}/web"
    [ -f "$context/Dockerfile" ] || die "源码包中未找到 web/Dockerfile"
  fi

  log "开始构建镜像（首次约需 2-5 分钟，请耐心等待）..."
  if ! docker build -t "$LOCAL_IMAGE" "$context"; then
    die "镜像构建失败。若服务器位于内网，请确认 Docker 能拉取 rust:1-slim-bookworm 基础镜像，并配置可用的镜像加速器"
  fi
}

main() {
  need_docker
  case "$MODE" in
    auto|pull|build) ;;
    *) die "MODE 只能是 auto、pull 或 build" ;;
  esac

  local run_image="$IMAGE"
  local pulled=0
  if [ "$MODE" != "build" ]; then
    log "尝试拉取预构建镜像: $IMAGE"
    if docker pull "$IMAGE" >/dev/null 2>&1; then
      pulled=1
      log "镜像拉取成功"
    else
      if [ "$MODE" = "pull" ]; then
        die "拉取镜像失败: $IMAGE（可改用 MODE=build 从源码构建）"
      fi
      warn "无法拉取预构建镜像，改为从源码构建"
    fi
  fi
  if [ "$pulled" -ne 1 ]; then
    build_from_source
    run_image="$LOCAL_IMAGE"
  fi

  if docker ps -a --format '{{.Names}}' 2>/dev/null | grep -qx "$CONTAINER"; then
    log "已存在容器 $CONTAINER，正在重建（数据卷保留）..."
    docker rm -f "$CONTAINER" >/dev/null
  fi

  local mount_args
  if [ -n "$DATA_DIR" ]; then
    mkdir -p "$DATA_DIR"
    mount_args=(-v "${DATA_DIR}:/data")
    log "数据目录挂载: ${DATA_DIR} -> /data"
  else
    mount_args=(-v "${VOLUME}:/data")
    log "数据卷: ${VOLUME} -> /data"
  fi

  log "启动容器 $CONTAINER（端口 ${PORT} -> 8080）..."
  if ! docker run -d \
      --name "$CONTAINER" \
      --restart unless-stopped \
      -p "${PORT}:8080" \
      -e PORT=8080 \
      -e DATA_DIR=/data \
      -e "MAX_FILE_MB=${MAX_FILE_MB}" \
      -e "MAX_REQUEST_MB=${MAX_REQUEST_MB}" \
      -e "JOB_TTL_MINUTES=${JOB_TTL_MINUTES}" \
      -e "MAX_CONCURRENCY=${MAX_CONCURRENCY}" \
      "${mount_args[@]}" \
      "$run_image" >/dev/null; then
    die "容器启动失败，请检查端口 ${PORT} 是否被占用（可用 PORT=9000 重新执行），或运行 docker logs $CONTAINER 查看原因"
  fi

  local healthy=0
  if command -v curl >/dev/null 2>&1; then
    for _ in $(seq 1 30); do
      if curl -fsS --max-time 2 "http://127.0.0.1:${PORT}/api/health" >/dev/null 2>&1; then
        healthy=1
        break
      fi
      sleep 1
    done
  else
    sleep 2
    healthy=1
  fi

  local ip
  ip="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
  [ -n "$ip" ] || ip="<服务器IP>"

  printf '\n'
  if [ "$healthy" -eq 1 ]; then
    printf '部署完成！\n'
  else
    printf '容器已启动，但健康检查暂未通过，请稍后查看日志：docker logs -f %s\n' "$CONTAINER"
  fi
  printf '  本机访问 : http://127.0.0.1:%s\n' "$PORT"
  printf '  内网访问 : http://%s:%s\n' "$ip" "$PORT"
  printf '  使用镜像 : %s\n' "$run_image"
  printf '  查看日志 : docker logs -f %s\n' "$CONTAINER"
  printf '  停止服务 : docker stop %s\n' "$CONTAINER"
  printf '  删除服务 : docker rm -f %s（数据卷保留，如需清理：docker volume rm %s）\n' "$CONTAINER" "$VOLUME"
  printf '  更新版本 : 重新执行本脚本即可（数据卷保留）\n'
}

main "$@"
