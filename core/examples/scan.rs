//! Prints how a scan went, without any file names.
//! `scan PATH [--fast]`, `scan PATH --reference`, `scan FILE --mft` (saved table with fixups applied).

use std::path::{Path, PathBuf};
use std::time::Instant;

use loft_core::index::{ROOT, flags};
use loft_core::scan::{Event, scan_mft_file, start};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(args.next().ok_or("usage: scan PATH [--fast|--reference|--mft]")?);
    let mode = args.next().unwrap_or_default();
    let started = Instant::now();
    if mode == "--reference" {
        reference(&path);
    } else {
        let (index, method) = if mode == "--mft" {
            (scan_mft_file(&path, 1024, true)?, "saved table".to_string())
        } else {
            let scan = start(path, mode == "--fast");
            let result = loop {
                if let Event::Done(result) = scan.events.recv()? {
                    break result?;
                }
            };
            if let Some(note) = result.note {
                println!("note: {note}");
            }
            println!("denied folders: {}", result.denied);
            (result.index, if result.fast { "fast" } else { "standard" }.to_string())
        };
        let count = |flag| {
            (1..index.len() as u32).filter(|&id| index.has(id, flag)).count()
        };
        let synthetic: u64 =
            index.children(ROOT).iter().filter(|&&c| index.has(c, flags::SYNTHETIC)).map(|&c| index.on_disk(c)).sum();
        let elapsed = started.elapsed();
        let memory = memory()?;
        println!("time to index: {:.3} s", elapsed.as_secs_f64());
        println!("private memory with the index: {} MB, peak: {} MB", memory.PagefileUsage >> 20, memory.PeakPagefileUsage >> 20);
        println!("method: {method}");
        println!("files: {}, folders: {}", index.files(ROOT), index.folders(ROOT));
        println!("size: {} bytes, on disk: {} bytes", index.size(ROOT), index.on_disk(ROOT));
        println!("of which synthetic: {synthetic} bytes");
        println!(
            "links: {}, extra hard link names: {}, cloud: {}",
            count(flags::LINK),
            count(flags::HARD_LINK),
            count(flags::CLOUD)
        );
    }
    println!("time: {:.3} s", started.elapsed().as_secs_f64());
    Ok(())
}

fn memory() -> windows::core::Result<PROCESS_MEMORY_COUNTERS> {
    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: the structure and its size match.
    unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)?;
    }
    Ok(memory)
}

/// The plain way, on one thread, to check the numbers against. Links are counted, not followed.
fn reference(root: &Path) {
    let (mut files, mut folders, mut links, mut bytes, mut denied) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            denied += 1;
            continue;
        };
        for entry in entries.flatten() {
            let (Ok(kind), Ok(meta)) = (entry.file_type(), entry.metadata()) else { continue };
            if kind.is_symlink() {
                links += 1;
            } else if kind.is_dir() {
                folders += 1;
                stack.push(entry.path());
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    println!("reference: files {files}, folders {folders}, links {links}, denied {denied}");
    println!("size: {bytes} bytes (every hard link name counted)");
}
