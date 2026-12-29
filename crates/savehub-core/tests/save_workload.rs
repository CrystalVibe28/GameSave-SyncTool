//! 合成存檔基準。時間僅供比較，驗證以完整檔案內容為準。
use std::{fs, time::Instant};

use savehub_core::backup_restore::{Change, backup, backup_dir, backup_file, copy_verified, stage, swap};
use savehub_core::scanner::{HashCache, Kind, Rules, Target, scan};

#[cfg(target_os = "linux")]
fn counters() -> [u64; 5] {
    let io = fs::read_to_string("/proc/self/io").unwrap();
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    let cpu = stat.rsplit_once(')').unwrap().1.split_whitespace().collect::<Vec<_>>();
    let field = |text: &str, name| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    [
        field(&io, "rchar:"),
        field(&io, "wchar:"),
        cpu[11].parse().unwrap(),
        cpu[12].parse().unwrap(),
        field(&status, "VmHWM:"),
    ]
}

fn measure<T>(label: &str, work: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    let before = counters();
    let start = Instant::now();
    let result = work();
    eprintln!("{label} {:?}", start.elapsed());
    #[cfg(target_os = "linux")]
    {
        let end = counters();
        eprintln!(
            "  rchar={} wchar={} user_ticks={} system_ticks={} peak_KiB={}",
            end[0] - before[0],
            end[1] - before[1],
            end[2] - before[2],
            end[3] - before[3],
            end[4]
        );
    }
    result
}

#[test]
#[ignore = "手動量測 1,024 份合成存檔的掃描與完整還原"]
fn save_workload() {
    let dir = tempfile::tempdir().unwrap();
    let target = Target {
        id: "fixture".into(),
        key: "save".into(),
        kind: Kind::Directory,
        path: dir.path().to_owned(),
        rules: Rules::new(&[], &[]).unwrap(),
    };
    let settled = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let write = |i: u32, version: u8| {
        let mut bytes = vec![version; 64 * 1024];
        bytes[..4].copy_from_slice(&i.to_le_bytes());
        let path = target.resolve(&format!("{i:04}.sav"));
        fs::write(&path, bytes).unwrap();
        if version == 1 {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(settled)
                .unwrap();
        }
    };
    for i in 0..1024 {
        write(i, 1);
    }
    let mut cache = HashCache::new();
    let first = measure("cold", || scan(&target, &mut cache).unwrap());
    assert_eq!(first.len(), 1024);
    assert_eq!(cache.len(), 1024);
    let warm = measure("cached", || scan(&target, &mut cache).unwrap());
    assert_eq!(warm, first);
    write(0, 2);
    // 事件已知的路徑不能依賴時間戳解析度。
    cache.remove("0000.sav");
    let changed = measure("one", || scan(&target, &mut cache).unwrap());
    assert_ne!(first[0].hash, changed[0].hash);
    assert_eq!(&first[1..], &changed[1..]);
    let source = backup_dir(&target, "first");
    let initial = [Change {
        target: target.clone(),
        local: first.clone(),
        remote: vec![],
    }];
    write(0, 1);
    measure("backup", || backup(&initial, "first").unwrap());
    for i in 0..1024 {
        write(i, 3);
    }
    let local = scan(&target, &mut HashCache::new()).unwrap();
    let changes = [Change {
        target: target.clone(),
        local,
        remote: first.clone(),
    }];
    measure("restore", || {
        let staged = stage(&changes, &mut |_, entry, to| {
            copy_verified(&backup_file(&source, &entry.path), to, entry)
        })
        .unwrap();
        backup(&changes, "before-restore").unwrap();
        swap(&staged).unwrap();
    });
    let restored = scan(&target, &mut HashCache::new()).unwrap();
    assert_eq!(restored.len(), first.len());
    for (actual, expected) in restored.iter().zip(&first) {
        assert_eq!((&actual.path, &actual.hash), (&expected.path, &expected.hash));
    }
}
