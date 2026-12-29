use crate::diagnostics;
use dlisp_core::compiler::{AOTCompiler, CompilerOptions, OptimizationLevel};
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use tracing::info;

fn runtime_in(dir: &Path) -> Option<PathBuf> {
    let archive = dir.join("libdlisp_runtime.a");
    if archive.is_file() {
        return Some(archive);
    }
    // Cargo may only have emitted a hashed archive under deps.
    fs::read_dir(dir.join("deps"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("libdlisp_runtime-") || !name.ends_with(".a") {
                return None;
            }
            let path = entry.path();
            let metadata = path.metadata().ok()?;
            metadata
                .is_file()
                .then(|| (metadata.modified().unwrap_or(std::time::UNIX_EPOCH), path))
        })
        .max()
        .map(|(_, path)| path)
}

fn find_runtime_staticlib(release: bool) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    if let Some(dir) = exe.as_deref().and_then(Path::parent) {
        // A debug CLI can request the corresponding release runtime.
        if release && dir.ends_with("debug") {
            if let Some(archive) = runtime_in(&dir.with_file_name("release")) {
                return Some(archive);
            }
        }
        if let Some(archive) = runtime_in(dir).or_else(|| dir.parent().and_then(runtime_in)) {
            return Some(archive);
        }
    }
    runtime_in(&Path::new("target").join(if release { "release" } else { "debug" }))
}

fn runtime_profile(path: &Path) -> &'static str {
    let dir = path.parent().and_then(|dir| {
        if dir.ends_with("deps") {
            dir.parent()
        } else {
            Some(dir)
        }
    });
    match dir.and_then(Path::file_name).and_then(|s| s.to_str()) {
        Some("debug") => "debug",
        Some("release") => "release",
        _ => "unknown",
    }
}

// Check identity without opening the output for reading on Unix.
#[cfg(unix)]
fn same_file(input: &Path, output: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let source = fs::metadata(input)?;
    let target = fs::metadata(output)?;
    Ok((source.dev(), source.ino()) == (target.dev(), target.ino()))
}

#[cfg(not(unix))]
use same_file::is_same_file as same_file;

pub async fn compile_file(
    file: PathBuf,
    output: Option<PathBuf>,
    optimize: bool,
    release: bool,
    linker: Option<&str>,
    runtime: Option<PathBuf>,
    explain_link: bool,
) -> anyhow::Result<()> {
    let content = diagnostics::read(&file)?;
    match diagnostics::parse(&file, &content) {
        Ok(forms) => {
            let mut options = CompilerOptions::default();
            if release {
                options.optimization_level = OptimizationLevel::SpeedAndSize;
                options.enable_verifier = false;
            } else if optimize {
                options.optimization_level = OptimizationLevel::Speed;
            }
            // A macro can change the process working directory while expanding.
            // Resolve both an explicit archive and the target/ fallback now.
            let runtime = runtime.or_else(|| find_runtime_staticlib(release)).map(
                |path| -> anyhow::Result<_> {
                    anyhow::ensure!(path.is_file(), "runtime is not a file: {}", path.display());
                    Ok(path.canonicalize()?)
                },
            );
            let compiler = AOTCompiler::with_options(options);
            let base_dir = file.parent().unwrap_or_else(|| Path::new("."));
            match compiler.compile_located(forms, base_dir).await {
                Ok(object) => {
                    let output_file = output
                        .or_else(|| file.file_stem().map(PathBuf::from))
                        .unwrap_or_else(|| PathBuf::from("a.out"));
                    let lib_path = runtime.transpose()?.ok_or_else(|| {
                        anyhow::anyhow!(
                            "failed to locate libdlisp_runtime static library (use --runtime PATH)"
                        )
                    })?;
                    if output_file.try_exists()? {
                        for input in std::iter::once(&file)
                            .chain(&object.dependencies)
                            .chain([&lib_path])
                        {
                            anyhow::ensure!(
                                !same_file(input, &output_file)?,
                                "input and output refer to the same file: {} ({})",
                                output_file.display(),
                                input.display()
                            );
                        }
                    }

                    let temp = tempfile::tempdir()?;
                    let object_file = temp.path().join("program.o");
                    fs::write(&object_file, object.bytes)?;

                    info!("Linking object file {:?} to {:?}", object_file, output_file);

                    if explain_link && !diagnostics::enabled() {
                        eprintln!(
                            "runtime={} profile={} linker={}",
                            lib_path.display(),
                            runtime_profile(&lib_path),
                            linker.unwrap_or("cc-default")
                        );
                    }
                    let mut link_cmd = Command::new("cc");
                    if let Some(linker) = linker {
                        link_cmd.arg(format!("-fuse-ld={linker}"));
                    }
                    link_cmd
                        .arg(&object_file)
                        .arg(&lib_path)
                        .arg("-lpthread")
                        .arg("-ldl")
                        .arg("-lm")
                        .arg("-lgc");

                    // Locate libgc the same way runtime/build.rs does
                    // (pkg-config), so Homebrew/system prefixes resolve on
                    // every platform without per-OS flag lists.
                    if let Ok(output) = Command::new("pkg-config")
                        .args(["--libs", "bdw-gc"])
                        .output()
                    {
                        if output.status.success() {
                            for flag in String::from_utf8_lossy(&output.stdout).split_whitespace() {
                                if let Some(dir) = flag.strip_prefix("-L") {
                                    link_cmd.arg(format!("-L{dir}"));
                                }
                            }
                        }
                    }

                    link_cmd.arg("-o").arg(&output_file);
                    if diagnostics::enabled() {
                        let result = link_cmd.output();
                        // JSON reporting exits the process, so clean up the object first.
                        drop(temp);
                        let failure = match result {
                            Ok(output) if output.status.success() => None,
                            Ok(output) => {
                                Some(String::from_utf8_lossy(&output.stderr).into_owned())
                            }
                            Err(error) => Some(error.to_string()),
                        };
                        if let Some(message) = failure {
                            diagnostics::fail(
                                &file.to_string_lossy(),
                                "link_error",
                                "link",
                                &message,
                                None,
                            );
                        }
                    } else {
                        let status = link_cmd.status()?;

                        anyhow::ensure!(status.success(), "Linking failed");
                    }
                    println!("Compiled to {:?}", output_file);
                    Ok(())
                }
                Err(e) => {
                    if diagnostics::enabled() {
                        diagnostics::fail(
                            &file.to_string_lossy(),
                            "compile_error",
                            "compile",
                            &e,
                            None,
                        );
                    }
                    eprintln!("Compilation Error: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Err(diagnostic) => {
            eprintln!("{diagnostic}");
            std::process::exit(1);
        }
    }
}
