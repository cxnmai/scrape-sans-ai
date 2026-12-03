//! Reference glyph shapes: the cipher templates shipped inside the Sans AI Chrome extension.
//!
//! Every obscured document carries a per-document font whose glyphs are perturbed copies of
//! one of these templates, so they are the ground truth for recognising glyphs. They are
//! downloaded on demand rather than vendored.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::glyphs::Template;
use crate::sources;

const EXTENSION_ID: &str = "deppnpihfgjhhfenghjjnjojemlhlnaj";
/// Style name and member path inside the extension package.
const MEMBERS: [(&str, &str); 3] = [
    ("regular", "fonts/cipher-template.ttf"),
    ("italic", "fonts/cipher-template-italic.ttf"),
    ("sans", "fonts/cipher-template-sans.ttf"),
];

pub fn default_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("scrape-sans-ai").join("templates")
}

/// Download the extension package and extract the cipher templates into `dest`.
pub fn fetch(dest: &Path) -> Result<Vec<PathBuf>> {
    let url = format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=140.0\
         &acceptformat=crx2,crx3&x=id%3D{EXTENSION_ID}%26uc"
    );
    let (package, _) = sources::read(&url, None).context("downloading the Sans AI extension")?;
    // A CRX is a zip archive behind a signed header; the zip reader tolerates leading bytes.
    let mut archive = zip::ZipArchive::new(Cursor::new(package)).context("opening the extension package")?;
    fs::create_dir_all(dest)?;
    let mut written = Vec::new();
    for (style, member) in MEMBERS {
        let mut font = Vec::new();
        archive.by_name(member).with_context(|| format!("extension has no {member}"))?.read_to_end(&mut font)?;
        let path = dest.join(format!("{style}.ttf"));
        fs::write(&path, font)?;
        written.push(path);
    }
    Ok(written)
}

pub fn load(directory: Option<&Path>) -> Result<Vec<Template>> {
    let directory = directory.map_or_else(default_dir, Path::to_path_buf);
    if !MEMBERS.iter().all(|(style, _)| directory.join(format!("{style}.ttf")).exists()) {
        eprintln!("fetching Sans AI templates into {}", directory.display());
        fetch(&directory)?;
    }
    MEMBERS
        .iter()
        .map(|&(style, _)| {
            let path = directory.join(format!("{style}.ttf"));
            Template::parse(&fs::read(&path).with_context(|| format!("reading {}", path.display()))?, style)
        })
        .collect()
}
