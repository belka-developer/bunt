use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

/// Reads at most `max_bytes` from the end of a file and drops a partial leading line.
pub(crate) fn read_tail(path: &Path, max_bytes: usize) -> io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let take = len.min(max_bytes as u64);
    file.seek(SeekFrom::End(-(take as i64)))?;
    let mut bytes = Vec::with_capacity(take as usize);
    file.take(take).read_to_end(&mut bytes)?;
    if take < len {
        if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
            bytes.drain(..=newline);
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::read_tail;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn temp_file() -> PathBuf {
        std::env::temp_dir().join(format!(
            "bunt-tail-{}-{}.log",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn reads_only_complete_tail_lines_when_truncated() {
        let path = temp_file();
        fs::write(&path, "one\ntwo\nthree\n").unwrap();
        assert_eq!(read_tail(&path, 9).unwrap(), "three\n");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn preserves_small_file_and_bounds_output() {
        let path = temp_file();
        fs::write(&path, "short\n").unwrap();
        assert_eq!(read_tail(&path, 100).unwrap(), "short\n");
        let _ = fs::remove_file(path);
    }
}
