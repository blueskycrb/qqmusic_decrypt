use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use frida::{Frida, Message};
use serde_json::json;
use std::collections::HashSet;
use std::env::{current_dir, home_dir};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::Instant;

static FRIDA: LazyLock<Frida> = LazyLock::new(|| unsafe { Frida::obtain() });

const CHUNK_SIZE: usize = 4 * 1024 * 1024;
const HOOK_SCRIPT: &str = include_str!("../hook_qq_music.js");

#[derive(Parser, Debug)]
#[command(
    name = "qqmusic_des",
    version,
    about = "解密 QQ 音乐下载的 mflac / mgg 文件",
    long_about = "通过 Frida 附加到正在运行的 QQ 音乐进程，调用其内置解码器把 .mflac 转为 .flac、.mgg 转为 .ogg。"
)]
struct Cli {
    /// QQ 音乐下载目录，可重复指定（默认 ~/Music/VipSongsDownload）
    #[arg(short, long = "dir", value_name = "PATH")]
    dirs: Vec<PathBuf>,

    /// 输出目录（默认当前目录下的 output）
    #[arg(short, long, value_name = "PATH")]
    output: Option<PathBuf>,

    /// 仅扫描顶层目录，不递归子目录
    #[arg(long)]
    no_recursive: bool,

    /// 覆盖已存在的输出文件
    #[arg(short, long)]
    overwrite: bool,

    /// 只列出将要处理的文件，不附加 QQ 音乐进程
    #[arg(long)]
    dry_run: bool,

    /// 指定 QQ 音乐进程 PID（默认自动查找）
    #[arg(long, value_name = "PID")]
    pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Job {
    src: PathBuf,
    dst: PathBuf,
    size: u64,
}

#[derive(Debug, Default)]
struct Stats {
    done: usize,
    skipped: usize,
    failed: usize,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("[!] {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode> {
    let output = match &cli.output {
        Some(path) => path.clone(),
        None => current_dir()
            .context("无法获取当前目录")?
            .join("output"),
    };
    let source_dirs = resolve_source_dirs(cli)?;
    fs::create_dir_all(&output)
        .with_context(|| format!("无法创建输出目录: {}", output.display()))?;

    let recursive = !cli.no_recursive;
    let mut jobs = Vec::new();
    let mut seen_dst: HashSet<PathBuf> = HashSet::new();
    for dir in &source_dirs {
        println!("[*] 扫描目录: {}", dir.display());
        for job in collect_jobs(dir, &output, recursive)? {
            if !seen_dst.insert(job.dst.clone()) {
                println!("[!] 目标路径冲突，跳过: {}", job.src.display());
                continue;
            }
            jobs.push(job);
        }
    }

    if jobs.is_empty() {
        println!("[*] 未找到 .mflac / .mgg 文件");
        return Ok(ExitCode::SUCCESS);
    }

    println!("[*] 输出目录: {}", output.display());
    println!("[*] 共找到 {} 个待处理文件", jobs.len());

    if cli.dry_run {
        for (i, job) in jobs.iter().enumerate() {
            println!(
                "  [{}/{}] {} -> {} ({})",
                i + 1,
                jobs.len(),
                job.src.display(),
                job.dst.display(),
                human_size(job.size)
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut stats = Stats::default();
    let mut pending: Vec<Job> = Vec::new();
    for job in jobs {
        if job.dst.exists() && !cli.overwrite {
            println!("[*] 已存在，跳过: {}", job.dst.display());
            stats.skipped += 1;
            continue;
        }
        if job.size == 0 {
            eprintln!("[!] 跳过空文件: {}", job.src.display());
            stats.failed += 1;
            continue;
        }
        pending.push(job);
    }

    if pending.is_empty() {
        print_summary(&stats);
        return Ok(exit_code(&stats));
    }

    let device_manager = frida::DeviceManager::obtain(&FRIDA);
    let device = device_manager
        .get_local_device()
        .context("无法获取本地 Frida 设备")?;
    println!("[*] Frida version: {}", Frida::version());
    println!("[*] Device name: {}", device.get_name());

    let (pid, name) = find_qq_music_process(&device, cli.pid)?;
    println!("[*] 已选择进程: {} (PID {})", name, pid);

    let session = device.attach(pid).with_context(|| {
        format!(
            "无法附加到进程 {name} (PID {pid})：请以管理员身份运行，并确认本程序位数与 QQ 音乐进程一致"
        )
    })?;

    let mut script_option = frida::ScriptOption::default();
    let mut script = session
        .create_script(HOOK_SCRIPT, &mut script_option)
        .context("创建 Frida 脚本失败")?;
    script.handle_message(Handler)?;
    script
        .load()
        .context("加载 Frida 脚本失败：请确认 QQ 音乐正在运行且版本兼容")?;
    println!("[*] Frida 脚本已注入");

    let total = pending.len();
    for (i, job) in pending.iter().enumerate() {
        print!("[{}/{}] {} ... ", i + 1, total, job.src.display());
        let _ = std::io::stdout().flush();
        let started = Instant::now();
        match process_job(&mut script, job, i) {
            Ok(bytes) => {
                println!(
                    "完成 ({}, {:.1}s)",
                    human_size(bytes),
                    started.elapsed().as_secs_f64()
                );
                stats.done += 1;
            }
            Err(err) => {
                println!("失败");
                eprintln!("      {err:#}");
                stats.failed += 1;
            }
        }
    }

    print_summary(&stats);
    Ok(exit_code(&stats))
}

fn resolve_source_dirs(cli: &Cli) -> Result<Vec<PathBuf>> {
    if !cli.dirs.is_empty() {
        for dir in &cli.dirs {
            if !dir.is_dir() {
                bail!(
                    "下载目录不存在或不是目录: {}（请检查 --dir 参数）",
                    dir.display()
                );
            }
        }
        return Ok(cli.dirs.clone());
    }

    let default_dir = home_dir()
        .context("无法获取用户主目录")?
        .join("Music")
        .join("VipSongsDownload");
    if !default_dir.is_dir() {
        bail!(
            "未找到 QQ 音乐默认下载目录: {}\n    请先在 QQ 音乐中下载歌曲，或使用 --dir 指定下载目录",
            default_dir.display()
        );
    }
    Ok(vec![default_dir])
}

fn collect_jobs(root: &Path, output: &Path, recursive: bool) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    walk_dir(root, root, output, recursive, &mut jobs)?;
    jobs.sort_by(|a, b| a.dst.cmp(&b.dst));
    Ok(jobs)
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    output: &Path,
    recursive: bool,
    jobs: &mut Vec<Job>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("无法读取目录: {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("无法读取文件类型: {}", path.display()))?;

        if file_type.is_dir() {
            // 输出目录位于下载目录内部时，避免把输出文件再当作源文件扫描。
            if recursive && !same_dir(&path, output) {
                walk_dir(root, &path, output, recursive, jobs)?;
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }

        let Some(new_ext) = path.extension().and_then(target_extension) else {
            continue;
        };
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let mut dst_rel = rel;
        dst_rel.set_extension(new_ext);
        let dst = output.join(dst_rel);
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        jobs.push(Job { src: path, dst, size });
    }
    Ok(())
}

fn target_extension(ext: &OsStr) -> Option<&'static str> {
    if ext.eq_ignore_ascii_case("mflac") {
        Some("flac")
    } else if ext.eq_ignore_ascii_case("mgg") {
        Some("ogg")
    } else {
        None
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn find_qq_music_process(
    device: &frida::Device<'_>,
    wanted_pid: Option<u32>,
) -> Result<(u32, String)> {
    let processes = device.enumerate_processes();

    if let Some(pid) = wanted_pid {
        let process = processes
            .iter()
            .find(|process| process.get_pid() == pid)
            .with_context(|| format!("找不到 PID 为 {pid} 的进程"))?;
        return Ok((pid, process.get_name().to_string()));
    }

    let mut candidates: Vec<(u8, u32, String)> = Vec::new();
    for process in &processes {
        let name = process.get_name();
        let lower = name.to_ascii_lowercase();
        if !lower.contains("qqmusic") {
            continue;
        }
        let base = lower.strip_suffix(".exe").unwrap_or(&lower);
        let rank = if base == "qqmusic" {
            0
        } else if lower.contains("helper")
            || lower.contains("crash")
            || lower.contains("service")
            || lower.contains("update")
            || lower.contains("report")
        {
            // 跳过辅助进程，避免附加到无法加载 QQMusicCommon.dll 的进程。
            continue;
        } else {
            1
        };
        candidates.push((rank, process.get_pid(), name.to_string()));
    }

    candidates.sort_by_key(|(rank, pid, _)| (*rank, *pid));
    let Some((_, pid, name)) = candidates.first().cloned() else {
        bail!("未找到 QQ 音乐进程，请先启动并登录 QQ 音乐");
    };
    if candidates.len() > 1 {
        let others: Vec<String> = candidates
            .iter()
            .skip(1)
            .map(|(_, p, n)| format!("{n} (PID {p})"))
            .collect();
        println!(
            "[*] 发现多个候选进程，使用 {name} (PID {pid})，忽略: {}",
            others.join(", ")
        );
    }
    Ok((pid, name))
}

fn process_job(script: &mut frida::Script<'_>, job: &Job, index: usize) -> Result<u64> {
    let parent = job.dst.parent().context("目标路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建目录: {}", parent.display()))?;

    let tmp = temp_path(&job.dst, index);
    let src = job.src.to_str().with_context(|| {
        format!("源文件路径包含无法识别的字符: {}", job.src.display())
    })?;
    let tmp_str = tmp.to_str().with_context(|| {
        format!("临时文件路径包含无法识别的字符: {}", tmp.display())
    })?;

    let result = (|| -> Result<u64> {
        let value = script
            .exports
            .call("decrypt", Some(json!([src, tmp_str, CHUNK_SIZE])))
            .with_context(|| format!("调用解密脚本失败: {}", job.src.display()))?
            .ok_or_else(|| anyhow!("解密脚本未返回结果"))?;

        let size = value.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let written = value.get("written").and_then(|v| v.as_u64()).unwrap_or(0);
        if size == 0 || written != size {
            bail!("解密结果不完整: 期望 {size} 字节，实际写入 {written} 字节");
        }

        let actual = fs::metadata(&tmp)
            .with_context(|| format!("无法读取临时文件: {}", tmp.display()))?
            .len();
        if actual != written {
            bail!("临时文件大小不一致: 期望 {written} 字节，实际 {actual} 字节");
        }

        if job.dst.exists() {
            fs::remove_file(&job.dst)
                .with_context(|| format!("无法覆盖输出文件: {}", job.dst.display()))?;
        }
        fs::rename(&tmp, &job.dst).with_context(|| {
            format!(
                "无法重命名文件: {} -> {}",
                tmp.display(),
                job.dst.display()
            )
        })?;
        Ok(written)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn temp_path(dst: &Path, index: usize) -> PathBuf {
    let digest = format!("{:x}", md5::compute(dst.to_string_lossy().as_bytes()));
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    dir.join(format!(".{digest}.{}.{index}.part", std::process::id()))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn print_summary(stats: &Stats) {
    println!(
        "[*] 处理完成: 成功 {}, 跳过 {}, 失败 {}",
        stats.done, stats.skipped, stats.failed
    );
}

fn exit_code(stats: &Stats) -> ExitCode {
    if stats.failed > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

struct Handler;

impl frida::ScriptHandler for Handler {
    fn on_message(&mut self, message: Message, _data: Option<Vec<u8>>) {
        match message {
            Message::Log(log) => println!("[frida] {}", log.payload),
            Message::Error(err) => eprintln!(
                "[frida:error] {} ({}:{})",
                err.description, err.file_name, err.line_number
            ),
            Message::Send(_) => {}
            Message::Other(value) => eprintln!("[frida:other] {value}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qqmusic_des_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn maps_extensions_case_insensitively() {
        assert_eq!(target_extension(OsStr::new("mflac")), Some("flac"));
        assert_eq!(target_extension(OsStr::new("MGG")), Some("ogg"));
        assert_eq!(target_extension(OsStr::new("mp3")), None);
    }

    #[test]
    fn human_size_formats_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn collects_jobs_recursively_and_preserves_structure() {
        let root = temp_dir("root");
        let output = temp_dir("out");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("a.mflac"), b"1234").unwrap();
        fs::write(root.join("nested").join("b.MGG"), b"12").unwrap();
        fs::write(root.join("ignore.txt"), b"x").unwrap();

        let jobs = collect_jobs(&root, &output, true).unwrap();
        assert_eq!(jobs.len(), 2);
        assert!(
            jobs.iter()
                .any(|job| job.dst == output.join("a.flac") && job.size == 4)
        );
        assert!(
            jobs.iter()
                .any(|job| job.dst == output.join("nested").join("b.ogg"))
        );

        let top_only = collect_jobs(&root, &output, false).unwrap();
        assert_eq!(top_only.len(), 1);
        assert_eq!(top_only[0].dst, output.join("a.flac"));

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&output);
    }

    #[test]
    fn skips_output_directory_inside_source() {
        let root = temp_dir("nested_output");
        let output = root.join("output");
        fs::create_dir_all(&output).unwrap();
        fs::write(root.join("song.mgg"), b"1").unwrap();
        fs::write(output.join("old.mflac"), b"1").unwrap();

        let jobs = collect_jobs(&root, &output, true).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].src, root.join("song.mgg"));

        let _ = fs::remove_dir_all(&root);
    }
}
