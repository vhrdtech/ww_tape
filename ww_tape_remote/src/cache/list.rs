//! The files the home last listed, kept so that a folder opens while the home is not reached.
//!
//! One file per scope, `list-` and 64 hex digits of a hash of the scope: 8 bytes of [MAGIC], the number of files, then
//! for each its length, whether it is closed, whether it was read here, and its name and generation, each after its
//! own length; at the end the BLAKE3 hash of all before it. Numbers are u64, little-endian. It is written under
//! another name and renamed, so a crash leaves the old list or the new one.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;

use super::{BlockCache, CacheError, Held, failed};
use crate::blocks::{narrow, wide};
use crate::transport::{ChangeMark, Generation, ListedFile, Listing};

const MAGIC: [u8; 8] = *b"WWTLIST1";
/// What the names of the lists start with.
const PREFIX: &str = "list-";
/// The longest list kept, 64 MiB: a longer one is not, and its folder doesn't open while the home is not reached.
const LIST_LEN_MAX: u64 = 64 << 20;

/// The mark of a kept listing, which no home gives: the first listing of the home differs from it.
const KEPT: ChangeMark = ChangeMark(u64::MAX);

/// Files by their name, at the generation and length whose end was read here.
pub(crate) type ReadHere = BTreeMap<String, ListedFile>;

/// The home's files `listing`, each as it was last read here, by this program (`here`) or another (`kept`): that
/// length opens without the home, a newer one whose end is not here doesn't.
fn joined<'a>(
    listing: &'a Listing,
    here: &'a ReadHere,
    kept: &'a ReadHere,
) -> impl Iterator<Item = (&'a ListedFile, bool)> {
    listing.files.iter().map(move |listed| {
        let read = [here, kept].into_iter().filter_map(|m| m.get(&listed.name));
        read.max_by_key(|f| (f.generation == listed.generation, f.len))
            .map_or((listed, false), |f| (f, true))
    })
}

fn to_bytes<'a>(files: impl Iterator<Item = (&'a ListedFile, bool)>) -> Vec<u8> {
    let mut count = 0_u64;
    let mut body = Vec::new();
    for (file, read) in files {
        count = count.saturating_add(1);
        let numbers = [file.len, u64::from(file.closed), u64::from(read)];
        numbers
            .iter()
            .for_each(|n| body.extend_from_slice(&n.to_le_bytes()));
        for field in [file.name.as_bytes(), file.generation.as_bytes()] {
            body.extend_from_slice(&wide(field.len()).to_le_bytes());
            body.extend_from_slice(field);
        }
    }
    let mut out = [&MAGIC[..], &count.to_le_bytes(), &body].concat();
    let hash = blake3::hash(&out);
    out.extend_from_slice(hash.as_bytes());
    out
}

/// The files of a list and whether each was read here; None when the bytes are not what [to_bytes] writes.
fn from_bytes(bytes: &[u8]) -> Option<Vec<(ListedFile, bool)>> {
    let (all, hash) = bytes.split_last_chunk::<{ blake3::OUT_LEN }>()?;
    if blake3::hash(all).as_bytes() != hash {
        return None;
    }
    let mut left = all.strip_prefix(&MAGIC)?;
    let count = number(&mut left)?;
    let mut out = Vec::new();
    for _ in 0..count {
        let (len, closed, read) = (number(&mut left)?, number(&mut left)?, number(&mut left)?);
        let name = String::from_utf8(field(&mut left)?.to_vec()).ok()?;
        let generation = Generation::new(field(&mut left)?);
        let file = ListedFile {
            name,
            generation,
            len,
            closed: closed != 0,
        };
        out.push((file, read != 0));
    }
    Some(out)
}

fn number(left: &mut &[u8]) -> Option<u64> {
    let (n, rest) = left.split_first_chunk()?;
    *left = rest;
    Some(u64::from_le_bytes(*n))
}

fn field<'a>(left: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = narrow(number(left)?);
    let (field, rest) = left.split_at_checked(len)?;
    *left = rest;
    Some(field)
}

impl BlockCache {
    fn list_path(&self, scope: &str) -> PathBuf {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&MAGIC);
        hasher.update(scope.as_bytes());
        let hex = hasher.finalize().to_hex();
        self.0.dir.join(format!("{PREFIX}{hex}"))
    }

    /// The files of `scope` as they were last listed and read here; None when no good list was kept.
    pub(crate) fn kept_listing(&self, scope: &str) -> Result<Option<Listing>, CacheError> {
        let _held = self.hold()?;
        let listing = self.read_list(scope).map(|files| Listing {
            files: files.into_iter().map(|(file, _)| file).collect(),
            mark: KEPT,
        });
        Ok(listing.filter(|l| l.check().is_ok()))
    }

    fn read_list(&self, scope: &str) -> Option<Vec<(ListedFile, bool)>> {
        let file = std::fs::File::open(self.list_path(scope)).ok()?;
        let mut bytes = Vec::new();
        file.take(LIST_LEN_MAX).read_to_end(&mut bytes).ok()?;
        from_bytes(&bytes)
    }

    /// Keep what `newest` gives as the list of `scope`; None: there is nothing new. It is called with the folder held,
    /// so of two threads the later one writes the later list.
    pub(crate) fn keep_listing(
        &self,
        scope: &str,
        newest: impl FnOnce() -> Option<(std::sync::Arc<Listing>, ReadHere)>,
    ) -> Result<(), CacheError> {
        let _held = self.hold()?;
        let Some((listing, here)) = newest() else {
            return Ok(());
        };
        let kept: ReadHere = self
            .read_list(scope)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, read)| *read)
            .map(|(file, _)| (file.name.clone(), file))
            .collect();
        let bytes = to_bytes(joined(&listing, &here, &kept));
        let path = self.list_path(scope);
        if wide(bytes.len()) > LIST_LEN_MAX {
            return Err(failed("keeping the list of files", &path)(
                io::ErrorKind::FileTooLarge.into(),
            ));
        }
        let new = path.with_extension("new");
        std::fs::write(&new, bytes).map_err(failed("writing the file", &new))?;
        std::fs::rename(&new, &path).map_err(failed("renaming the file", &path))
    }
}

/// Remove every list of the folder held.
pub(super) fn remove_lists(held: &Held<'_>) -> Result<(), CacheError> {
    let dir = &held.cache.dir;
    let what = "listing the cache's folder";
    for item in std::fs::read_dir(dir).map_err(failed(what, dir))? {
        let item = item.map_err(failed(what, dir))?;
        let name = item.file_name();
        if name.to_str().is_some_and(|n| n.starts_with(PREFIX)) {
            let path = item.path();
            std::fs::remove_file(&path).map_err(failed("removing the file", &path))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, generation: u8, len: u64) -> ListedFile {
        ListedFile {
            name: name.to_owned(),
            generation: Generation::new([generation]),
            len,
            closed: false,
        }
    }

    #[test]
    fn a_list_reads_back_and_a_damaged_one_does_not() {
        let files = [file("a", 1, 7), file("ü", 2, 0)];
        let bytes = to_bytes(files.iter().zip([true, false]));
        let read: Vec<_> = files.into_iter().zip([true, false]).collect();
        assert_eq!(from_bytes(&bytes), Some(read));
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 1;
            assert_eq!(from_bytes(&damaged), None, "byte {at}");
            assert_eq!(from_bytes(&bytes[..at]), None, "cut at {at}");
        }
    }

    /// A file read here is listed as it was read; a file read at the home's generation goes before an older one.
    #[test]
    fn files_are_listed_as_they_were_read() {
        let listing = Listing {
            files: vec![file("a", 2, 100), file("b", 1, 50), file("c", 1, 9)],
            mark: ChangeMark(3),
        };
        let map = |files: Vec<ListedFile>| -> ReadHere {
            files.into_iter().map(|f| (f.name.clone(), f)).collect()
        };
        let here = map(vec![file("a", 1, 500), file("b", 1, 20)]);
        let kept = map(vec![file("a", 2, 60), file("b", 1, 30), file("gone", 1, 1)]);
        let got: Vec<_> = joined(&listing, &here, &kept)
            .map(|(f, read)| (f.clone(), read))
            .collect();
        assert_eq!(
            got,
            [
                (file("a", 2, 60), true),
                (file("b", 1, 30), true),
                (file("c", 1, 9), false)
            ]
        );
    }
}
