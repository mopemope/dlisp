use crate::diagnostics;
use dlisp_core::compiler::{AOTCompiler, CompilerOptions, OptimizationLevel};
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use tracing::info;

fn find_runtime_staticlib(release: bool) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let profile = if release { "release" } else { "debug" };
    candidates.push(PathBuf::from(format!(
        "target/{}/libdlisp_runtime.a",
        profile
    )));
    candidates.push(PathBuf::from(format!("target/{}/deps", profile)));

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join("libdlisp_runtime.a"));
            candidates.push(exe_dir.join("deps"));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(parent.join("libdlisp_runtime.a"));
                candidates.push(parent.join("deps"));
            }
        }
    }

    for candidate in candidates {
        if candidate.is_file()
            && candidate
                .file_name()
                .is_some_and(|n| n == "libdlisp_runtime.a")
        {
            return Some(candidate);
        }
        if candidate.is_dir() {
            if let Ok(entries) = fs::read_dir(&candidate) {
                let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
                for entry in entries.flatten() {
                    let path = entry.path();
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default();
                    if name.starts_with("libdlisp_runtime-") && name.ends_with(".a") {
                        let modified = entry
                            .metadata()
                            .and_then(|m| m.modified())
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                        let should_replace = match &best {
                            Some((current, _)) => modified > *current,
                            None => true,
                        };
                        if should_replace {
                            best = Some((modified, path));
                        }
                    }
                }
                if let Some((_, path)) = best {
                    return Some(path);
                }
            }
        }
    }

    None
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
            let compiler = AOTCompiler::with_options(options);
            let base_dir = file.parent().unwrap_or_else(|| Path::new("."));
            match compiler.compile_located(forms, base_dir).await {
                Ok(object) => {
                    let output_file = output
                        .or_else(|| file.file_stem().map(PathBuf::from))
                        .unwrap_or_else(|| PathBuf::from("a.out"));
                    if output_file.try_exists()? {
                        for input in std::iter::once(&file).chain(&object.dependencies) {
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

                    let lib_path = find_runtime_staticlib(release).ok_or_else(|| {
                        anyhow::anyhow!("failed to locate libdlisp_runtime static library")
                    })?;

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
