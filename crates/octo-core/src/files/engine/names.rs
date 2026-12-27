//! From records to the list the user sees, and to names a device can store.
use super::records::{Records, Ref, Step, Version};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use unicode_normalization::UnicodeNormalization;

const MAX_NAME: usize = 255;

/// One line of the list: a file or a folder (`hash` empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Unique in the list; no file's path is also a folder.
    pub path: String,
    pub size: u64,
    pub modified: i64,
    pub hash: String,
    /// The versions behind it: more than one when the same content was put at one path
    /// apart. The first is the one that began first.
    pub heads: Vec<Ref>,
}

impl Item {
    pub fn is_dir(&self) -> bool {
        self.hash.is_empty()
    }
}

type Same<'a> = Vec<(Ref, &'a Version)>;

struct Group<'a> {
    heads: Vec<Ref>,
    first: &'a Version,
    order: Vec<Step>,
}

/// The list of a space: the same records give the same list on every device, sorted by path.
///
/// Same path and content is one line. Of different contents at one path the one that began
/// first keeps the name, the others get the name of the device that made them. So does a
/// file at a path that is also a folder.
pub fn items(records: &Records) -> Vec<Item> {
    let mut by_path: BTreeMap<&str, BTreeMap<&str, Same>> = BTreeMap::new();
    for (r, v) in records.live() {
        let same = by_path.entry(&v.path).or_default();
        same.entry(&v.hash).or_default().push((r, v));
    }
    let mut taken: HashSet<String> = HashSet::new();
    for path in by_path.keys() {
        taken.extend(parents(path).map(String::from));
    }
    let mut out = vec![];
    let mut renamed: Vec<Group> = vec![];
    for (path, same) in &by_path {
        let mut groups: Vec<Group> = same
            .values()
            .map(|g| group(records, g, same.len() > 1))
            .collect();
        groups.sort_by(|a, b| a.order.cmp(&b.order));
        // a folder keeps its name: the paths of its files contain it
        if let Some(i) = groups.iter().position(|g| g.first.is_dir()) {
            let dir = groups.remove(i);
            taken.insert(path.to_string());
            out.push(item(path.to_string(), dir));
        }
        let mut groups = groups.into_iter();
        if !taken.contains(*path)
            && let Some(g) = groups.next()
        {
            taken.insert(path.to_string());
            out.push(item(path.to_string(), g));
        }
        renamed.extend(groups);
    }
    // only once every real path is known, so that no given name takes one
    for g in &mut renamed {
        if g.order.is_empty() {
            g.order = records.chain(&g.heads[0]);
        }
    }
    renamed.sort_by(|a, b| a.order.cmp(&b.order));
    for g in renamed {
        let device = clean(&g.first.device);
        let path = free(&g.first.path, &device, &|p| taken.contains(p));
        taken.insert(path.clone());
        out.push(item(path, g));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn group<'a>(records: &Records, same: &[(Ref, &'a Version)], clash: bool) -> Group<'a> {
    let mut with_order: Vec<(Vec<Step>, &(Ref, &Version))> = same
        .iter()
        .map(|x| {
            // only needed to choose between several
            let needed = clash || same.len() > 1;
            let order = if needed { records.chain(&x.0) } else { vec![] };
            (order, x)
        })
        .collect();
    with_order.sort_by(|a, b| a.0.cmp(&b.0));
    let first = same
        .iter()
        .find(|x| x.0 == with_order[0].1.0)
        .map_or(same[0].1, |x| x.1);
    Group {
        heads: with_order.iter().map(|(_, x)| x.0.clone()).collect(),
        first,
        order: with_order.swap_remove(0).0,
    }
}

fn item(path: String, g: Group) -> Item {
    Item {
        path,
        size: g.first.size,
        modified: g.first.modified,
        hash: g.first.hash.clone(),
        heads: g.heads,
    }
}

/// `a/b/c` -> `a`, `a/b`.
pub(super) fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

pub(super) fn under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A device name usable inside a file name.
pub(super) fn clean(device: &str) -> String {
    let s: String = device
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if "/\\:*?\"<>|".contains(c) { '-' } else { c })
        .take(40)
        .collect();
    match s.trim() {
        "" => "copy".into(),
        s => s.into(),
    }
}

/// `dir/a.txt` with `note` -> `dir/a (note).txt`, then `dir/a (note 2).txt` and so on; an
/// empty note gives `dir/a (2).txt`.
pub(super) fn free(path: &str, note: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let (dir, name) = match path.rfind('/') {
        Some(i) => path.split_at(i + 1),
        None => ("", path),
    };
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut n = 1u64;
    loop {
        let mark = match (note, n) {
            ("", n) => format!(" ({})", n + 1),
            (d, 1) => format!(" ({d})"),
            (d, n) => format!(" ({d} {n})"),
        };
        // an "extension" that leaves no room is part of the name
        let (stem, ext) = if mark.len() + ext.len() < MAX_NAME {
            (stem, ext)
        } else {
            (name, "")
        };
        let stem = cut(stem, MAX_NAME - mark.len() - ext.len());
        let candidate = format!("{dir}{stem}{mark}{ext}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// At most `max` bytes of `s`, at a character boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// What the file system of a device cannot store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NameRules {
    /// `a.txt` and `A.txt` are one file (Windows, macOS), and so are two encodings of an
    /// accented letter (macOS).
    pub ignores_case: bool,
    /// No `* ? " < > |`, no dot or space at the end of a name (Windows, Android storage).
    pub reserved: bool,
}

/// Where each item goes on this device's disk: list path -> local path, the same wherever
/// possible. `current` is the present state: an item there keeps its local path while it is
/// usable, so a new file never renames one that is already on the disk.
pub fn local_paths(
    items: &[Item],
    rules: NameRules,
    current: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let fold = |p: &str| {
        if rules.ignores_case {
            fold_case(p)
        } else {
            p.to_string()
        }
    };
    let wish = |x: &Item| {
        if rules.reserved {
            storable(&x.path)
        } else {
            x.path.clone()
        }
    };
    let mut folders: HashSet<String> = HashSet::new();
    for x in items {
        let w = wish(x);
        folders.extend(parents(&w).map(&fold));
        if x.is_dir() {
            folders.insert(fold(&w));
        }
    }
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    // folders that differ only in case are one folder on the disk
    for x in items.iter().filter(|x| x.is_dir()) {
        out.insert(x.path.clone(), wish(x));
    }
    let files = || items.iter().filter(|x| !x.is_dir());
    let mut place = |x: &Item, p: String| {
        let f = fold(&p);
        if folders.contains(&f) || out.contains_key(&x.path) || !used.insert(f) {
            return false;
        }
        out.insert(x.path.clone(), p);
        true
    };
    for x in files() {
        if let Some(p) = current.get(&x.path)
            && parent(p) == parent(&wish(x))
        {
            place(x, p.clone());
        }
    }
    for x in files() {
        place(x, wish(x));
    }
    for x in files()
        .filter(|x| !out.contains_key(&x.path))
        .collect::<Vec<_>>()
    {
        let p = free(&wish(x), "", &|p| {
            let f = fold(p);
            folders.contains(&f) || used.contains(&f)
        });
        used.insert(fold(&p));
        out.insert(x.path.clone(), p);
    }
    out
}

/// Equal for names some file system takes as one. Upper case first, as Windows compares: the
/// two lower-case sigmas have one capital.
pub fn fold_case(p: &str) -> String {
    let upper: String = p.nfc().flat_map(char::to_uppercase).collect();
    upper.to_lowercase().nfc().collect()
}

fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// `path` with everything Windows refuses in names replaced by `_`.
fn storable(path: &str) -> String {
    let part = |c: &str| {
        let mut s: String = c
            .chars()
            .map(|c| if "*?\"<>|".contains(c) { '_' } else { c })
            .collect();
        if s.ends_with(['.', ' ']) {
            s.pop();
            s.push('_');
        }
        s
    };
    path.split('/').map(part).collect::<Vec<_>>().join("/")
}
