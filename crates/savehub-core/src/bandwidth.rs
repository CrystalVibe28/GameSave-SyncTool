//! 自動同步在同一條工作執行緒逐款、逐檔處理。只限制該執行緒的 blob 流量，
//! 不影響同一個 Api 上的手動操作、授權、輪詢或租約續期。
use std::cell::Cell;
use std::io::{self, Read};
use std::time::Duration;

thread_local! {
    static BYTES_PER_SECOND: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn background<T>(kib: u32, work: impl FnOnce() -> T) -> T {
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            BYTES_PER_SECOND.set(self.0);
        }
    }
    let _restore = Restore(BYTES_PER_SECOND.replace(u64::from(kib) * 1024));
    work()
}

pub(crate) fn block_size(requested: usize) -> usize {
    match BYTES_PER_SECOND.get() {
        0 => requested,
        rate => requested.min((rate / 4).min(65536) as usize),
    }
}

pub(crate) struct Paced<R>(pub R);

impl<R: Read> Read for Paced<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = block_size(buf.len());
        let n = self.0.read(&mut buf[..size])?;
        let rate = BYTES_PER_SECOND.get();
        if n != 0 && rate != 0 {
            // 上傳交給 HTTP 前、下載交給檔案前扣除實際位元組，單次最多等 250 ms。
            std::thread::sleep(Duration::from_nanos((n as u64 * 1_000_000_000).div_ceil(rate)));
        }
        Ok(n)
    }
}
