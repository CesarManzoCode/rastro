//! Symbol store on disk and its bounded cache (contract §4.1).
//!
//! Layout under the store root: `js/<id>.map` with `js/<id>.min.js`, and `jvm/<map_id>.txt`.
//! Parsed symbol sets live in a synchronous `moka` cache weighed by their estimated size in
//! bytes; absent sets are remembered for [`MISSING_TTL`] in a separate negative cache. A capacity
//! of 0 disables both, so every query reads and parses from disk.
//!
//! A JVM symbol set is an R8 mapping parsed by [`crate::r8`]; the warnings of a mapping (a
//! version newer than the supported one) go to the sink given with [`SymbolStore::with_warnings`]
//! each time it is read from disk.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use moka::sync::Cache;
use sha2::{Digest, Sha256};

use crate::r8::{self, R8Error, R8Mapping};
use crate::sourcemap::{self, SourceMap, SourceMapError, text};

/// Default capacity of the symbol cache: 1 GiB.
pub const DEFAULT_CACHE_BYTES: u64 = 1 << 30;

/// How long an absent symbol set is remembered before the disk is checked again.
pub const MISSING_TTL: Duration = Duration::from_secs(60);

/// Most absent symbol sets remembered at once.
const MAX_MISSING_ENTRIES: u64 = 100_000;

/// Longest accepted symbol id; longer ids are treated as absent.
const MAX_ID_LEN: usize = 128;

/// Hex characters of the sha256 used as id when a frame has no `chunk_id`.
const FILENAME_ID_LEN: usize = 32;

/// Kind of symbol set, which decides its path in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    /// `js/<id>.map` and `js/<id>.min.js`.
    Js,
    /// `jvm/<id>.txt`, the R8 mapping.
    Jvm,
}

/// Cache key: the kind and the id of a symbol set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SymbolKey {
    pub kind: SymbolKind,
    pub id: String,
}

impl SymbolKey {
    pub fn js(id: impl Into<String>) -> Self {
        SymbolKey {
            kind: SymbolKind::Js,
            id: id.into(),
        }
    }

    pub fn jvm(id: impl Into<String>) -> Self {
        SymbolKey {
            kind: SymbolKind::Jvm,
            id: id.into(),
        }
    }

    /// Path of the main file of the set under `root`; `None` when the id is not a safe file
    /// name (only ASCII letters, digits, `.`, `_` and `-`, not starting with `.`).
    pub fn path(&self, root: &Path) -> Option<PathBuf> {
        if !is_safe_id(&self.id) {
            return None;
        }
        Some(match self.kind {
            SymbolKind::Js => root.join("js").join(format!("{}.map", self.id)),
            SymbolKind::Jvm => root.join("jvm").join(format!("{}.txt", self.id)),
        })
    }

    /// Path of the minified file that goes with a JS map.
    fn minified_path(&self, root: &Path) -> Option<PathBuf> {
        (self.kind == SymbolKind::Js && is_safe_id(&self.id))
            .then(|| root.join("js").join(format!("{}.min.js", self.id)))
    }
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Store id of a JS frame without `chunk_id`: the first 32 hex characters of the sha256 of the
/// `filename` without query or fragment.
pub fn filename_id(filename: &str) -> String {
    let end = filename.find(['?', '#']).unwrap_or(filename.len());
    let digest = Sha256::digest(&filename.as_bytes()[..end]);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(FILENAME_ID_LEN);
    for &byte in digest.iter().take(FILENAME_ID_LEN / 2) {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

/// A minified JavaScript file with its line ranges precomputed.
#[derive(Debug)]
pub struct MinifiedSource {
    text: String,
    lines: Vec<(usize, usize)>,
}

impl MinifiedSource {
    pub fn new(text: String) -> Self {
        let lines = text::line_spans(&text);
        MinifiedSource { text, lines }
    }

    /// Line `index` (base 0) without its terminator.
    pub fn line(&self, index: u32) -> Option<&str> {
        let &(start, end) = self.lines.get(usize::try_from(index).ok()?)?;
        self.text.get(start..end)
    }

    fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.capacity()
            + self.lines.capacity() * size_of::<(usize, usize)>()
    }
}

/// A JS symbol set: the decoded source map and, when present, its minified file.
#[derive(Debug)]
pub struct JsSymbols {
    pub map: SourceMap,
    /// `None` when `js/<id>.min.js` is absent; names then come from the map alone.
    pub minified: Option<MinifiedSource>,
}

impl JsSymbols {
    pub fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            + self.map.approx_bytes()
            + self
                .minified
                .as_ref()
                .map_or(0, MinifiedSource::approx_bytes)
    }
}

/// A parsed symbol set, the value kept in the cache.
#[derive(Debug)]
pub enum SymbolSet {
    Js(JsSymbols),
    Jvm(R8Mapping),
}

impl SymbolSet {
    pub fn approx_bytes(&self) -> usize {
        match self {
            SymbolSet::Js(js) => js.approx_bytes(),
            SymbolSet::Jvm(mapping) => mapping.approx_bytes(),
        }
    }
}

/// A symbol set that is present but cannot be used; the event becomes `corrupt_symbol_set`.
#[derive(Debug, Clone, thiserror::Error)]
pub enum CorruptSymbolSet {
    #[error("{path}: {error}")]
    SourceMap {
        path: PathBuf,
        error: SourceMapError,
    },
    #[error("{path}: {error}")]
    R8 { path: PathBuf, error: R8Error },
    #[error("{path}: {error}")]
    Io { path: PathBuf, error: String },
}

enum LoadError {
    Missing,
    Corrupt(CorruptSymbolSet),
}

/// Counters and size of the symbol cache, for the metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Queries answered from the cache, present or remembered as absent.
    pub hits: u64,
    /// Queries that went to disk.
    pub misses: u64,
    /// Estimated bytes of the parsed sets held now.
    pub bytes: u64,
    /// Parsed sets held now.
    pub entries: u64,
}

/// Receives the path and each warning of a symbol set read from disk.
pub type WarningSink = Arc<dyn Fn(&Path, &str) + Send + Sync>;

/// The symbol store: a directory on disk behind a bounded cache. Safe to share across threads.
pub struct SymbolStore {
    root: PathBuf,
    cache: Option<Cache<SymbolKey, Arc<SymbolSet>>>,
    missing: Option<Cache<SymbolKey, ()>>,
    hits: AtomicU64,
    misses: AtomicU64,
    on_warning: Option<WarningSink>,
}

impl SymbolStore {
    /// A store over `root` with a cache of at most `capacity_bytes` (0 disables the cache).
    pub fn new(root: impl Into<PathBuf>, capacity_bytes: u64) -> Self {
        let (cache, missing) = if capacity_bytes == 0 {
            (None, None)
        } else {
            let cache: Cache<SymbolKey, Arc<SymbolSet>> = Cache::builder()
                .max_capacity(capacity_bytes)
                .weigher(|_key: &SymbolKey, set: &Arc<SymbolSet>| {
                    u32::try_from(set.approx_bytes()).unwrap_or(u32::MAX)
                })
                .build();
            let missing: Cache<SymbolKey, ()> = Cache::builder()
                .max_capacity(MAX_MISSING_ENTRIES)
                .time_to_live(MISSING_TTL)
                .build();
            (Some(cache), Some(missing))
        };
        SymbolStore {
            root: root.into(),
            cache,
            missing,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            on_warning: None,
        }
    }

    /// The same store, calling `sink` with the warnings of every symbol set it reads from disk.
    pub fn with_warnings(mut self, sink: impl Fn(&Path, &str) + Send + Sync + 'static) -> Self {
        self.on_warning = Some(Arc::new(sink));
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The symbol set for `key`: `Ok(None)` when absent, an error when present but unusable.
    pub fn get(&self, key: &SymbolKey) -> Result<Option<Arc<SymbolSet>>, CorruptSymbolSet> {
        let (Some(cache), Some(missing)) = (&self.cache, &self.missing) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return match self.load(key) {
                Ok(set) => Ok(Some(Arc::new(set))),
                Err(LoadError::Missing) => Ok(None),
                Err(LoadError::Corrupt(error)) => Err(error),
            };
        };
        if missing.contains_key(key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let mut loaded = false;
        let result = cache.try_get_with(key.clone(), || {
            loaded = true;
            self.load(key).map(Arc::new)
        });
        let counter = if loaded { &self.misses } else { &self.hits };
        counter.fetch_add(1, Ordering::Relaxed);
        match result {
            Ok(set) => Ok(Some(set)),
            Err(error) => match &*error {
                LoadError::Missing => {
                    missing.insert(key.clone(), ());
                    Ok(None)
                }
                LoadError::Corrupt(error) => Err(error.clone()),
            },
        }
    }

    /// The JS symbol set with store id `id`.
    pub fn js(&self, id: &str) -> Result<Option<Arc<SymbolSet>>, CorruptSymbolSet> {
        self.get(&SymbolKey::js(id))
    }

    /// The R8 mapping with id `map_id`.
    pub fn jvm(&self, map_id: &str) -> Result<Option<Arc<SymbolSet>>, CorruptSymbolSet> {
        self.get(&SymbolKey::jvm(map_id))
    }

    /// Current counters and size. Applies pending cache maintenance first, so `bytes` and
    /// `entries` reflect evictions already decided.
    pub fn stats(&self) -> CacheStats {
        let (bytes, entries) = match &self.cache {
            Some(cache) => {
                cache.run_pending_tasks();
                (cache.weighted_size(), cache.entry_count())
            }
            None => (0, 0),
        };
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            bytes,
            entries,
        }
    }

    fn load(&self, key: &SymbolKey) -> Result<SymbolSet, LoadError> {
        let Some(path) = key.path(&self.root) else {
            return Err(LoadError::Missing);
        };
        let Some(bytes) = read_optional(&path)? else {
            return Err(LoadError::Missing);
        };
        match key.kind {
            SymbolKind::Js => {
                let decoded = sourcemap::decode(&bytes).map_err(|error| {
                    LoadError::Corrupt(CorruptSymbolSet::SourceMap {
                        path: path.clone(),
                        error,
                    })
                })?;
                drop(bytes);
                let minified = match key.minified_path(&self.root) {
                    Some(min_path) => read_optional(&min_path)?.map(|bytes| {
                        MinifiedSource::new(String::from_utf8_lossy(&bytes).into_owned())
                    }),
                    None => None,
                };
                Ok(SymbolSet::Js(JsSymbols {
                    map: decoded.map,
                    minified,
                }))
            }
            SymbolKind::Jvm => {
                let mapping = r8::parse(&bytes).map_err(|error| {
                    LoadError::Corrupt(CorruptSymbolSet::R8 {
                        path: path.clone(),
                        error,
                    })
                })?;
                if let Some(sink) = &self.on_warning {
                    for warning in &mapping.warnings {
                        sink(path.as_path(), warning.as_str());
                    }
                }
                Ok(SymbolSet::Jvm(mapping))
            }
        }
    }
}

/// Reads `path`; `None` when it does not exist, corrupt on any other I/O error.
fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, LoadError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(LoadError::Corrupt(CorruptSymbolSet::Io {
            path: path.to_path_buf(),
            error: error.to_string(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_id_ignores_query_and_fragment() {
        let id = filename_id("https://shop.example/assets/app.min.js");
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_eq!(
            filename_id("https://shop.example/assets/app.min.js?v=2#x"),
            id
        );
        assert_eq!(
            filename_id("https://shop.example/assets/app.min.js#top"),
            id
        );
        // sha256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
        assert_eq!(filename_id("abc"), "ba7816bf8f01cfea414140de5dae2223");
    }

    #[test]
    fn unsafe_ids_have_no_path() {
        let root = Path::new("/symbols");
        assert_eq!(
            SymbolKey::js("abc-1.2_x").path(root),
            Some(PathBuf::from("/symbols/js/abc-1.2_x.map"))
        );
        assert_eq!(
            SymbolKey::jvm("9f2c").path(root),
            Some(PathBuf::from("/symbols/jvm/9f2c.txt"))
        );
        for id in [
            "",
            "../etc/passwd",
            ".hidden",
            "a/b",
            "a b",
            &"x".repeat(129),
        ] {
            assert_eq!(SymbolKey::js(id).path(root), None, "{id:?}");
        }
    }
}
