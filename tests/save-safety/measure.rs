//! 存檔合成負載共用的程序計數器。
use std::time::Instant;
#[cfg(target_os = "linux")]
use std::fs;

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

pub fn measure<T>(label: &str, work: impl FnOnce() -> T) -> T {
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
