//! Private of one device with nothing kept after a change, so that what is on the disk is
//! exactly what the list shows.
#![allow(dead_code)]
use octo_core::crypto::Key;
use octo_core::files::engine::Net;
use octo_core::files::private::BlobReader;
use octo_core::files::private_space::PrivateSpace;
use octo_core::files::space::Line;
use octo_core::files::{FileEntry, FilesError};
use std::io::Read;
use std::path::Path;

pub struct PrivateFiles(PrivateSpace);

type Res<T> = Result<T, FilesError>;

fn entry(l: Line) -> FileEntry {
    FileEntry {
        path: l.path,
        kind: l.kind,
        size: l.size,
        modified: l.modified,
    }
}

impl PrivateFiles {
    pub fn open(root: &Path, key: Key) -> Res<Self> {
        let s = PrivateSpace::open(root, key, "node")?;
        s.set_net(Net {
            period_ms: 0,
            ..s.net()
        });
        Ok(Self(s))
    }

    fn settle<T>(&self, r: Res<T>) -> Res<T> {
        self.0.upkeep()?;
        r
    }

    pub fn list(&self) -> Res<Vec<FileEntry>> {
        Ok(self.0.list()?.into_iter().map(entry).collect())
    }

    pub fn write_from(&self, path: &str, src: &mut dyn Read) -> Res<FileEntry> {
        self.settle(self.0.write(path, src, false)).map(entry)
    }

    pub fn write(&self, path: &str, data: &[u8]) -> Res<FileEntry> {
        self.write_from(path, &mut &data[..])
    }

    pub fn open_read(&self, path: &str) -> Res<(u64, BlobReader)> {
        let o = self.0.open_from(path, |_, _| 0)?;
        Ok((o.size, o.reader))
    }

    pub fn read(&self, path: &str) -> Res<Vec<u8>> {
        let mut out = vec![];
        let mut r = self.open_read(path)?.1;
        r.read_to_end(&mut out)
            .map_err(octo_core::files::private::stream_err)?;
        Ok(out)
    }

    pub fn size(&self, path: &str) -> Res<u64> {
        self.0.size(path)
    }

    pub fn mkdir(&self, path: &str) -> Res<()> {
        self.settle(self.0.mkdir(path))
    }

    pub fn rename(&self, from: &str, to: &str) -> Res<()> {
        self.settle(self.0.rename(from, None, to))
    }

    pub fn delete(&self, path: &str) -> Res<()> {
        self.settle(self.0.delete_empty(path))
    }
}
