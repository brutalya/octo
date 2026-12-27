//! Both spaces as one: what devices tell each other and what the user does is the same for
//! Public and Private.
use super::FilesError;
use super::engine::{Ask, Fetch, Purge, Records, Ref, Storage};
use super::private::BlobReader;
use super::private_space::PrivateSpace;
use super::public::PublicFiles;
use super::space::{Changes, Line, Old, Removed, Since, Space};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

/// A space while it is used, see [`super::Files::on`].
pub enum AnySpace<'a> {
    Public(&'a Space, &'a PublicFiles),
    Private(&'a PrivateSpace),
}

impl AnySpace<'_> {
    /// Size of the content and the content from byte `from` on (from its start if there is no
    /// such byte), with the byte it starts at.
    pub fn content(&self, hash: &str, from: u64) -> Result<(u64, u64, BlobReader), FilesError> {
        let pick = |size| if from < size { from } else { 0 };
        match self {
            Self::Public(s, d) => {
                let mut f = std::fs::File::open(s.content(d, hash)?)?;
                let size = f.metadata()?.len();
                f.seek(SeekFrom::Start(pick(size)))?;
                Ok((size, pick(size), Box::new(f)))
            }
            Self::Private(p) => {
                let (size, r) = p.content_from(hash, &pick)?;
                Ok((size, pick(size), r))
            }
        }
    }

    /// Whether the content the list shows at `path` is a file on this device.
    pub fn shown_here(&self, path: &str) -> Result<bool, FilesError> {
        match self {
            Self::Public(s, d) => Ok(s.local(d, path)?.is_some()),
            Self::Private(p) => Ok(p.size(path).is_ok()),
        }
    }

    /// See [`PrivateSpace::merge_storage`]; only Private is kept sealed.
    pub fn merge_storage(
        &self,
        others: &[(Records, Option<String>)],
        s: &Storage,
        id_of: &dyn Fn(&str) -> String,
        still: &dyn Fn() -> bool,
    ) -> Result<bool, FilesError> {
        match self {
            Self::Public(..) => Err(FilesError::Invalid),
            Self::Private(p) => p.merge_storage(others, s, id_of, still),
        }
    }

    /// See [`PrivateSpace::storage_work`].
    pub fn storage_work(
        &self,
        s: &Storage,
        id_of: &dyn Fn(&str) -> String,
    ) -> Result<(Vec<Fetch>, Vec<Purge>), FilesError> {
        match self {
            Self::Public(..) => Err(FilesError::Invalid),
            Self::Private(p) => Ok(p.storage_work(s, id_of)),
        }
    }

    pub fn rev_above(&self, rev: u64) -> Result<(), FilesError> {
        match self {
            Self::Public(..) => Err(FilesError::Invalid),
            Self::Private(p) => p.rev_above(rev),
        }
    }

    pub fn available(&self) -> Result<bool, FilesError> {
        match self {
            Self::Public(s, d) => s.available(d),
            Self::Private(p) => p.available(),
        }
    }

    pub fn list(&self) -> Result<Vec<Line>, FilesError> {
        match self {
            Self::Public(s, d) => s.list(d),
            Self::Private(p) => p.list(),
        }
    }

    pub fn shown(&self, path: &str) -> Result<Option<Ref>, FilesError> {
        match self {
            Self::Public(s, d) => s.shown(d, path),
            Self::Private(p) => Ok(p.shown(path)),
        }
    }

    pub fn deleted(&self) -> Result<Vec<Old>, FilesError> {
        match self {
            Self::Public(s, d) => s.deleted(d),
            Self::Private(p) => Ok(p.deleted()),
        }
    }

    pub fn versions(&self, path: &str) -> Result<Vec<Old>, FilesError> {
        match self {
            Self::Public(s, d) => s.versions(d, path),
            Self::Private(p) => p.versions(path),
        }
    }

    pub fn lost_with(&self, period_ms: u64) -> Result<usize, FilesError> {
        match self {
            Self::Public(s, d) => s.lost_with(d, period_ms),
            Self::Private(p) => Ok(p.lost_with(period_ms)),
        }
    }

    pub fn progress(&self, node: &str) -> Result<(u64, u64), FilesError> {
        match self {
            Self::Public(s, d) => s.progress(d, node),
            Self::Private(p) => Ok(p.progress(node)),
        }
    }

    pub fn set_device(&self, name: &str) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.set_device(d, name),
            Self::Private(p) => p.set_device(name),
        }
    }

    pub fn set_autosync(&self, on: bool) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.set_autosync(d, on),
            Self::Private(p) => p.set_autosync(on),
        }
    }

    pub fn leave_network(&self) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.leave_network(d),
            Self::Private(p) => p.leave_network(),
        }
    }

    pub fn rename(&self, from: &str, shown: Option<&Ref>, to: &str) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.rename(d, from, shown, to),
            Self::Private(p) => p.rename(from, shown, to),
        }
    }

    pub fn delete(&self, path: &str, shown: Option<&Ref>) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.delete(d, path, shown),
            Self::Private(p) => p.delete(path, shown),
        }
    }

    pub fn remove(&self, path: &str, shown: Option<&Ref>) -> Result<Removed, FilesError> {
        match self {
            Self::Public(s, d) => s.remove(d, path, shown),
            Self::Private(p) => p.remove(path, shown),
        }
    }

    pub fn answered(&self, answers: &[(String, u64, bool)]) -> Result<usize, FilesError> {
        match self {
            Self::Public(s, d) => s.answered(d, answers),
            Self::Private(p) => p.answered(answers),
        }
    }

    pub fn get(&self, path: &str, shown: Option<&Ref>) -> Result<Vec<Fetch>, FilesError> {
        match self {
            Self::Public(s, d) => s.get(d, path, shown),
            Self::Private(p) => p.get(path, shown),
        }
    }

    pub fn unwant(&self, path: &str) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.unwant(d, path),
            Self::Private(p) => p.unwant(path),
        }
    }

    pub fn restore(&self, what: &[Ref], onto: Option<(&str, &Ref)>) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.restore(d, what, onto),
            Self::Private(p) => p.restore(what, onto),
        }
    }

    pub fn since(&self, from: &Since) -> Result<Changes, FilesError> {
        match self {
            Self::Public(s, d) => s.since(d, from),
            Self::Private(p) => p.since(from),
        }
    }

    pub fn known(&self) -> Result<BTreeMap<String, u64>, FilesError> {
        match self {
            Self::Public(s, d) => s.known(d),
            Self::Private(p) => Ok(p.known()),
        }
    }

    pub fn merge(&self, c: Changes, still: &dyn Fn() -> bool) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.merge(d, c, still),
            Self::Private(p) => p.merge(c, still),
        }
    }

    pub fn confirm(&self, ask: &Ask) -> Result<bool, FilesError> {
        match self {
            Self::Public(s, d) => s.confirm(d, ask),
            Self::Private(p) => p.confirm(ask),
        }
    }

    pub fn fetches(&self) -> Result<Vec<Fetch>, FilesError> {
        match self {
            Self::Public(s, d) => s.fetches(d),
            Self::Private(p) => Ok(p.fetches()),
        }
    }

    pub fn holders(&self, hash: &str) -> Result<Vec<String>, FilesError> {
        match self {
            Self::Public(s, d) => s.holders(d, hash),
            Self::Private(p) => Ok(p.holders(hash)),
        }
    }

    pub fn version(&self, r: &Ref) -> Result<Option<(String, u64)>, FilesError> {
        match self {
            Self::Public(s, d) => s.version(d, r),
            Self::Private(p) => Ok(p.version(r)),
        }
    }

    pub fn has(&self, hash: &str) -> Result<bool, FilesError> {
        match self {
            Self::Public(s, d) => s.has(d, hash),
            Self::Private(p) => Ok(p.has(hash)),
        }
    }

    pub fn arrived(&self, hash: &str, src: &mut dyn Read) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.arrived(d, hash, src),
            Self::Private(p) => p.arrived(hash, src),
        }
    }

    /// Content that is here belongs here, unless the user removed it.
    pub fn keep_here(&self, hashes: &[String]) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.keep_here(d, hashes),
            Self::Private(p) => p.keep_here(hashes),
        }
    }

    pub fn stored(&self, hashes: &[String]) -> Result<(), FilesError> {
        match self {
            Self::Public(s, d) => s.stored(d, hashes),
            Self::Private(p) => p.stored(hashes),
        }
    }

    pub fn upkeep(&self) -> Result<Vec<Ask>, FilesError> {
        match self {
            Self::Public(s, d) => s.upkeep(d),
            Self::Private(p) => p.upkeep(),
        }
    }
}
