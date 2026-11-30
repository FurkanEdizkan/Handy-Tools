//! List what an archive holds without extracting it. Zip and 7z read their index; a
//! tarball has none, so it is decompressed and scanned (nothing is written).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::extract::{counted, is_split_7z, open_stream, sevenz_err, stream_output_name, zip_err};
use crate::format::{self, Format};
use crate::{Code, Error, Progress, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Link,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Dir => "dir",
            Kind::Link => "link",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    /// Uncompressed size, when the format records it.
    pub size: Option<u64>,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub struct Listing {
    pub format: Format,
    pub volumes: Vec<PathBuf>,
    pub missing: Vec<String>,
    /// First `limit` entries.
    pub entries: Vec<Entry>,
    pub total_entries: u64,
    /// Sum of known uncompressed file sizes.
    pub total_size: u64,
    pub truncated: bool,
}

pub fn list(
    src: &Path,
    password: Option<&str>,
    limit: Option<usize>,
    p: &Arc<Progress>,
) -> Result<Listing> {
    let meta = std::fs::metadata(src).map_err(|e| Error::io(src.display(), e))?;
    let format = format::detect(src)
        .filter(|_| meta.is_file())
        .ok_or_else(|| {
            Error::new(
                Code::UnsupportedInput,
                format!("{} is not a recognised archive", src.display()),
            )
        })?;
    let (volumes, missing) = format::volumes(src, format);
    p.total.store(meta.len(), Ordering::Relaxed);
    let mut out = Listing {
        format,
        volumes,
        missing,
        entries: Vec::new(),
        total_entries: 0,
        total_size: 0,
        truncated: false,
    };
    let limit = limit.unwrap_or(usize::MAX);
    let mut push = |e: Entry| {
        out.total_entries += 1;
        if e.kind == Kind::File {
            out.total_size += e.size.unwrap_or(0);
        }
        if out.entries.len() < limit {
            out.entries.push(e);
        } else {
            out.truncated = true;
        }
    };

    match format {
        Format::Tar(codec) => {
            let mut ar = tar::Archive::new(open_stream(src, codec, p)?);
            for entry in ar.entries().map_err(|e| Error::io("tar", e))? {
                let e = entry.map_err(|e| Error::io("tar", e))?;
                let t = e.header().entry_type();
                if t.is_pax_global_extensions() {
                    continue;
                }
                let kind = if t.is_dir() {
                    Kind::Dir
                } else if t.is_symlink() || t.is_hard_link() {
                    Kind::Link
                } else if t.is_file() || t == tar::EntryType::Continuous || t.is_gnu_sparse() {
                    Kind::File
                } else {
                    Kind::Other
                };
                push(Entry {
                    name: String::from_utf8_lossy(&e.path_bytes()).into_owned(),
                    size: (kind == Kind::File).then(|| e.size()),
                    kind,
                });
            }
        }
        Format::Zip => {
            let mut ar = zip::ZipArchive::new(counted(src, p)?).map_err(zip_err)?;
            for i in 0..ar.len() {
                // raw: names and sizes are readable without the password
                let f = ar.by_index_raw(i).map_err(zip_err)?;
                let kind = if f.is_symlink() {
                    Kind::Link
                } else if f.is_dir() {
                    Kind::Dir
                } else {
                    Kind::File
                };
                push(Entry {
                    name: f.name().map_err(zip_err)?.into_owned(),
                    size: (kind == Kind::File).then(|| f.size()),
                    kind,
                });
            }
        }
        Format::SevenZ if !is_split_7z(src) => {
            let pw = password.map_or_else(sevenz_rust2::Password::empty, Into::into);
            let ar = sevenz_rust2::ArchiveReader::new(counted(src, p)?, pw).map_err(sevenz_err)?;
            for e in &ar.archive().files {
                let link = e.has_windows_attributes
                    && e.windows_attributes & 0x8000 != 0
                    && (e.windows_attributes >> 16) & 0o170000 == 0o120000;
                let kind = if link {
                    Kind::Link
                } else if e.is_directory() {
                    Kind::Dir
                } else {
                    Kind::File
                };
                push(Entry {
                    name: e.name().to_string(),
                    size: (kind == Kind::File).then(|| e.size()),
                    kind,
                });
            }
        }
        Format::Stream(_) => push(Entry {
            name: stream_output_name(src),
            size: None,
            kind: Kind::File,
        }),
        // ponytail: RAR and split 7z need the external tool to list; extract to inspect.
        Format::Rar | Format::SevenZ => p.warn(format!(
            "entry listing isn't available for {}; extract it to see the contents",
            if format == Format::Rar {
                "RAR"
            } else {
                "split 7z"
            }
        )),
    }
    Ok(out)
}
