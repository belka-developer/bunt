use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};

/// Сохраняет только последние `limit_bytes` вывода дочернего процесса.
pub(crate) struct Capture {
    sink: Arc<Mutex<BoundedFile>>,
    readers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Capture {
    pub(crate) fn new(path: &Path, limit_bytes: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        Ok(Self {
            sink: Arc::new(Mutex::new(BoundedFile {
                file,
                size: 0,
                limit: limit_bytes,
            })),
            readers: Mutex::new(Vec::new()),
        })
    }

    /// Запускает независимые readers: дочерний процесс никогда не блокируется из-за заполненных pipe-ов.
    pub(crate) fn attach(&self, child: &mut Child) {
        let mut readers = self.readers.lock().unwrap();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_reader(stdout, Arc::clone(&self.sink)));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_reader(stderr, Arc::clone(&self.sink)));
        }
    }

    /// Вызывается после остановки процесса, чтобы дочитать последние данные до анализа лога.
    pub(crate) fn finish(&self) {
        let readers = std::mem::take(&mut *self.readers.lock().unwrap());
        for reader in readers {
            let _ = reader.join();
        }
    }
}

struct BoundedFile {
    file: File,
    size: u64,
    limit: u64,
}

impl BoundedFile {
    fn write_chunk(&mut self, chunk: &[u8]) -> io::Result<()> {
        if self.limit == 0 || chunk.is_empty() {
            return Ok(());
        }

        let limit = self.limit.min(usize::MAX as u64) as usize;
        let bytes = if chunk.len() > limit {
            &chunk[chunk.len() - limit..]
        } else {
            chunk
        };
        if chunk.len() > limit {
            self.file.set_len(0)?;
            self.file.seek(SeekFrom::Start(0))?;
            self.size = 0;
        } else if self.size.saturating_add(bytes.len() as u64) > self.limit {
            let preserve = (self.limit - bytes.len() as u64) as usize;
            let from = self.size.saturating_sub(preserve as u64);
            self.file.seek(SeekFrom::Start(from))?;
            let mut tail = vec![0; preserve];
            self.file.read_exact(&mut tail)?;
            self.file.set_len(0)?;
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(&tail)?;
            self.size = preserve as u64;
        }
        self.file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    sink: Arc<Mutex<BoundedFile>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            let count = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let Ok(mut writer) = sink.lock() else {
                break;
            };
            if writer.write_chunk(&buffer[..count]).is_err() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::BoundedFile;
    use std::fs::{self, OpenOptions};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn keeps_only_the_latest_bytes_after_limit_is_reached() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("bunt-bounded-log-{nonce}.tmp"));
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let mut log = BoundedFile {
            file,
            size: 0,
            limit: 8,
        };
        log.write_chunk(b"12345").unwrap();
        log.write_chunk(b"6789").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"23456789");
        log.write_chunk(b"abcdefghijk").unwrap();
        drop(log);
        assert_eq!(fs::read(&path).unwrap(), b"defghijk");
        fs::remove_file(path).unwrap();
    }
}
