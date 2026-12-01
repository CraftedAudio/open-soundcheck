// SPDX-License-Identifier: GPL-3.0-or-later

//! Test helpers: a self-cleaning temp directory and a sparse in-memory sink.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::writer::WavSink;

/// A unique directory under the system temp dir, removed on drop.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-wav-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        TestDir(dir)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PAGE: u64 = 64 * 1024;

/// A seekable byte store that only keeps pages containing non-zero bytes,
/// so a >4 GiB WAV of silence fits in a few kilobytes (RF64 test).
#[derive(Default)]
pub struct SparseSink {
    pages: HashMap<u64, Box<[u8]>>,
    pos: u64,
    len: u64,
    pub syncs: usize,
}

impl SparseSink {
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Reads `n` bytes at `pos` (zeros where nothing was written).
    pub fn bytes_at(&mut self, pos: u64, n: usize) -> Vec<u8> {
        let mut buf = vec![0; n];
        self.seek(SeekFrom::Start(pos)).expect("seek");
        self.read_exact(&mut buf).expect("read");
        buf
    }
}

impl Write for SparseSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let page = self.pos / PAGE;
            let off = (self.pos % PAGE) as usize;
            let n = (PAGE as usize - off).min(buf.len() - done);
            let chunk = &buf[done..done + n];
            if let Some(p) = self.pages.get_mut(&page) {
                p[off..off + n].copy_from_slice(chunk);
            } else if chunk.iter().any(|&b| b != 0) {
                let mut p = vec![0u8; PAGE as usize].into_boxed_slice();
                p[off..off + n].copy_from_slice(chunk);
                self.pages.insert(page, p);
            }
            self.pos += n as u64;
            done += n;
        }
        self.len = self.len.max(self.pos);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for SparseSink {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let avail = self.len.saturating_sub(self.pos);
        let want = (buf.len() as u64).min(avail) as usize;
        let mut done = 0;
        while done < want {
            let page = self.pos / PAGE;
            let off = (self.pos % PAGE) as usize;
            let n = (PAGE as usize - off).min(want - done);
            match self.pages.get(&page) {
                Some(p) => buf[done..done + n].copy_from_slice(&p[off..off + n]),
                None => buf[done..done + n].fill(0),
            }
            self.pos += n as u64;
            done += n;
        }
        Ok(want)
    }
}

impl Seek for SparseSink {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

impl WavSink for SparseSink {
    fn sync(&mut self) -> io::Result<()> {
        self.syncs += 1;
        Ok(())
    }
}
