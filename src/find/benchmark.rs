use super::*;
use std::time::Instant;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

fn private_bytes() -> usize {
    let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&memory) as u32;
    unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), size);
    }
    memory.PrivateUsage
}

fn measure(label: &str, index: &Index, elapsed: Duration, before: usize) {
    let mut timings = Vec::new();
    for _ in 0..4 {
        for input in ["report", "mix", "invoice", "project", "song", "notebook", "2026", "izmir", "qzxv"] {
            for n in 1..=input.len() {
                let start = Instant::now();
                std::hint::black_box(index.search(&input[..n], None));
                timings.push(start.elapsed().as_secs_f64() * 1000.);
            }
        }
    }
    timings.sort_by(f64::total_cmp);
    println!(
        "{label} count={} build_ms={:.1} private_delta_MiB={:.1} samples={} median_ms={:.3} p95_ms={:.3}",
        index.entries.len(),
        elapsed.as_secs_f64() * 1000.,
        private_bytes().saturating_sub(before) as f64 / 1048576.,
        timings.len(),
        timings[timings.len() / 2],
        timings[(timings.len() * 95).div_ceil(100) - 1]
    );
}

#[test]
#[ignore = "creates an isolated synthetic tree in the build directory"]
fn generated_tree() {
    let root = std::env::current_exe().unwrap().with_file_name(format!("find-tree-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let names = ["report", "mix", "invoice", "project", "song", "notebook", "2026", "izmir"];
    for group in 0..100 {
        let dir = root.join(format!("folder{group}"));
        std::fs::create_dir(&dir).unwrap();
        for n in 0..1000 {
            let path = dir.join(format!("{}-{group}-{n}.txt", names[n % names.len()]));
            std::fs::File::create_new(path).unwrap();
        }
    }
    let stop = changes::Stop::default();
    let (send, rx) = mpsc::channel();
    assert!(changes::watch(root.clone(), send, stop.clone()));
    let mut index = Index::default();
    let before = private_bytes();
    let start = Instant::now();
    index.scan(&root, &stop);
    let elapsed = start.elapsed();
    assert_eq!(index.entries.len(), 100100);
    measure("generated", &index, elapsed, before);
    let file = root.join("new-file-probe.txt");
    let start = Instant::now();
    std::fs::File::create_new(&file).unwrap();
    let Request::Changed(base, paths) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else { panic!() };
    index.update(&base, &paths, &stop);
    assert_eq!(index.search("new-file-probe", None)[0].0, file);
    println!("generated new_file_ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
    stop.cancel();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "read-only aggregate measurements for the six known folders"]
fn real_folders() {
    let stop = changes::Stop::default();
    let (send, rx) = mpsc::channel();
    let mut index = Index::default();
    let before = private_bytes();
    let start = Instant::now();
    let mut available = 0;
    for root in roots(Vec::new()) {
        if !root.is_dir() {
            continue;
        }
        if changes::watch(root.clone(), send.clone(), stop.clone()) {
            available += 1;
        }
        index.scan(&root, &stop);
    }
    let elapsed = start.elapsed();
    println!("real watched_roots={available}");
    measure("real", &index, elapsed, before);
    if let Ok(Request::Changed(base, paths)) = rx.recv_timeout(Duration::from_secs(1)) {
        let start = Instant::now();
        index.update(&base, &paths, &stop);
        println!("real observed_changes={} processing_ms={:.3}", paths.len(), start.elapsed().as_secs_f64() * 1000.);
    } else {
        println!("real no observed changes");
    }
    stop.cancel();
}

#[test]
#[ignore = "in-memory stress benchmark"]
fn memory_only() {
    let mut index = Index::default();
    let before = private_bytes();
    let start = Instant::now();
    for n in 0..200000 {
        index.add(PathBuf::from(format!("C:/benchmark/dir{}/report-{n}.txt", n % 500)), 0);
    }
    measure("memory", &index, start.elapsed(), before);
}
