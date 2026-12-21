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
