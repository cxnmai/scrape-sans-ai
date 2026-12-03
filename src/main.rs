//! Recover plain text from Sans AI-obscured PDFs, web embeds and social posts.

mod bidi;
mod glyphs;
mod pdf;
mod perturb;
mod shaping;
mod sources;
mod templates;
mod web;

use std::io::Write;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use regex::Regex;

static HTML: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)@font-face|<(?:!doctype|html|body|div|style|p|span)\b").unwrap());

#[derive(Parser)]
#[command(name = "scrape-sans-ai", version, about = "Recover plain text from Sans AI-obscured PDFs, web embeds and social posts")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Decode a PDF, HTML page/embed, or obscured text.
    ///
    /// The input type is detected: PDF, HTML (with @font-face cipher fonts), or plain text
    /// (social-mode perturbation, or private-use text when --font is given).
    Decode {
        /// File path, URL, or - for stdin.
        #[arg(default_value = "-")]
        source: String,
        /// Cipher .ttf (path or URL) for private-use text copied without its page.
        #[arg(long)]
        font: Option<String>,
        /// Template font directory [default: user cache].
        #[arg(long)]
        templates: Option<PathBuf>,
    },
    /// Download the extension's template fonts.
    FetchTemplates {
        /// Target directory [default: user cache].
        #[arg(long)]
        dest: Option<PathBuf>,
    },
}

fn decode(data: &[u8], location: Option<&str>, font: Option<&str>, template_dir: Option<&PathBuf>) -> Result<String> {
    let templates = || templates::load(template_dir.map(PathBuf::as_path));
    if data.starts_with(b"%PDF") {
        return pdf::decode_pdf(data, &templates()?);
    }
    let text = String::from_utf8_lossy(data);
    if let Some(font) = font {
        let (font_bytes, _) = sources::read(font, None)?;
        let Some(cipher) = shaping::CipherFont::load(font_bytes, &templates()?, font)? else {
            bail!("{font} is not a Sans AI cipher font");
        };
        let mut styled = Vec::new();
        bidi::style(&text, Some((0, &cipher)), &mut styled);
        return Ok(bidi::render(&styled, &[cipher]));
    }
    if HTML.is_match(&text) {
        return web::decode_html(&text, location, &templates()?);
    }
    Ok(perturb::unperturb(&text))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::FetchTemplates { dest } => {
            for path in templates::fetch(&dest.unwrap_or_else(templates::default_dir))? {
                println!("{}", path.display());
            }
        }
        Command::Decode { source, font, templates } => {
            let (data, location) = sources::read(&source, None)?;
            let text = decode(&data, location.as_deref(), font.as_deref(), templates.as_ref())?;
            std::io::stdout().write_all(text.as_bytes())?;
        }
    }
    Ok(())
}
