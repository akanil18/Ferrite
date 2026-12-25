//! Times the copy engine against `std::fs::copy` one file at a time, and on
//! Windows against robocopy and Explorer's own copy (through the shell):
//!
//! `cargo run -p ferrite-core --release --example copy_bench -- <empty dir>
//! [small files] [big file MB]`
//!
//! Each number is the median of 3 runs. The dir must be empty or missing;
//! the test files in it are removed at the end.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use ferrite_core::copy::Control;
use ferrite_core::ops::{Op, Runner, SystemTrash};

type Method = (&'static str, fn(&Path, &Path) -> io::Result<()>);

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next().map(PathBuf::from) else {
        eprintln!("usage: copy_bench <empty dir> [small files] [big file MB]");
        return ExitCode::FAILURE;
    };
    let mut number = |default| args.next().and_then(|a| a.parse().ok()).unwrap_or(default);
    let (files, big_mb) = (number(10_000), number(1024));
    match run(&dir, files, big_mb) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run(dir: &Path, files: usize, big_mb: usize) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if fs::read_dir(dir)?.next().is_some() {
        return Err(io::Error::other(format!("{} is not empty", dir.display())));
    }
    let (small, big) = (dir.join("small"), dir.join("big"));
    for i in 0..files {
        let folder = small.join(format!("{:03}", i / 100));
        if i % 100 == 0 {
            fs::create_dir_all(&folder)?;
        }
        fs::write(folder.join(format!("{i}.txt")), vec![b'x'; 4096])?;
    }
    fs::create_dir_all(&big)?;
    let mut file = fs::File::create(big.join("big.bin"))?;
    let chunk: Vec<u8> = (0..1 << 20).map(|i: u32| (i * 7 % 251) as u8).collect();
    for _ in 0..big_mb {
        file.write_all(&chunk)?;
    }
    drop(file);

    let mut methods: Vec<Method> = vec![("Ferrite", ferrite), ("one at a time", one_by_one)];
    if cfg!(windows) {
        methods.push(("robocopy /MT:8", robocopy));
        methods.push(("Explorer (shell)", explorer));
    }
    println!("| copy | {files} files of 4 KB | {big_mb} MB file |");
    println!("|---|---|---|");
    // Rounds go through all methods, so caches favor none of them.
    let mut times = vec![[Vec::new(), Vec::new()]; methods.len()];
    for _ in 0..3 {
        for (m, (_, copy)) in methods.iter().enumerate() {
            for (s, source) in [&small, &big].into_iter().enumerate() {
                let to = dir.join("copy");
                let started = Instant::now();
                copy(source, &to)?;
                times[m][s].push(started.elapsed());
                fs::remove_dir_all(&to)?;
            }
        }
    }
    for ((name, _), [small, big]) in methods.iter().zip(&mut times) {
        println!("| {name} | {} | {} |", median(small), median(big));
    }
    fs::remove_dir_all(small)?;
    fs::remove_dir_all(big)
}

fn median(times: &mut [Duration]) -> String {
    times.sort();
    format!("{:.2} s", times[times.len() / 2].as_secs_f64())
}

fn ferrite(from: &Path, to: &Path) -> io::Result<()> {
    let op = Op::Copy {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
    };
    Runner::new(&SystemTrash, &Control::default())
        .run(&[op])
        .map_err(|e| e.error)
}

fn one_by_one(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            one_by_one(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn robocopy(from: &Path, to: &Path) -> io::Result<()> {
    let status = Command::new("robocopy")
        .args([from, to])
        .args(["/E", "/MT:8", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"])
        .stdout(Stdio::null())
        .status()?;
    // Below 8 is success.
    match status.code() {
        Some(0..8) => Ok(()),
        code => Err(io::Error::other(format!("robocopy failed: {code:?}"))),
    }
}

/// The copy dialog's engine, through .NET. Starting PowerShell is included.
fn explorer(from: &Path, to: &Path) -> io::Result<()> {
    let script = "Add-Type -AssemblyName Microsoft.VisualBasic; \
        [Microsoft.VisualBasic.FileIO.FileSystem]::CopyDirectory(\
        $env:BENCH_FROM, $env:BENCH_TO, 'OnlyErrorDialogs')";
    let status = Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .env("BENCH_FROM", from)
        .env("BENCH_TO", to)
        .status()?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| io::Error::other("the shell copy failed"))
}
