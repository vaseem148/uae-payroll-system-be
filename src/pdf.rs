//! PDFs with Typst as a library: a template from `templates/`, its data as `data.json`, the fonts bundled in the
//! binary (Noto Sans and Noto Naskh Arabic, SIL Open Font License). Nothing is read from the disk or the network.

use anyhow::{Context, anyhow};
use chrono::{Datelike, NaiveDate};
use std::sync::LazyLock;
use typst::{
    Library, LibraryExt, World,
    diag::{FileError, FileResult},
    foundations::{Bytes, Datetime, Duration},
    syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot},
    text::{Font, FontBook},
    utils::LazyHash,
};
use typst_layout::PagedDocument;

pub const PAYSLIP: &str = include_str!("../templates/payslip.typ");
pub const LETTER: &str = include_str!("../templates/letter.typ");

struct Fonts {
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
}

static FONTS: LazyLock<Fonts> = LazyLock::new(|| {
    let files: [&'static [u8]; 4] = [
        include_bytes!("../fonts/NotoSans-Regular.ttf"),
        include_bytes!("../fonts/NotoSans-Bold.ttf"),
        include_bytes!("../fonts/NotoNaskhArabic-Regular.ttf"),
        include_bytes!("../fonts/NotoNaskhArabic-Bold.ttf"),
    ];
    let fonts: Vec<Font> = files.into_iter().flat_map(|f| Font::iter(Bytes::new(f))).collect();
    Fonts { book: LazyHash::new(FontBook::from_fonts(&fonts)), fonts }
});

static LIBRARY: LazyLock<LazyHash<Library>> = LazyLock::new(|| LazyHash::new(Library::default()));

fn file_id(path: &str) -> anyhow::Result<FileId> {
    let vpath = VirtualPath::new(path).map_err(|e| anyhow!("{e}"))?;
    Ok(RootedPath::new(VirtualRoot::Project, vpath).intern())
}

struct Document {
    main: Source,
    data_id: FileId,
    data: Bytes,
    today: NaiveDate,
}

impl World for Document {
    fn library(&self) -> &LazyHash<Library> {
        &LIBRARY
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &FONTS.book
    }

    fn main(&self) -> FileId {
        self.main.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() { Ok(self.main.clone()) } else { Err(FileError::NotSource) }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.data_id {
            Ok(self.data.clone())
        } else if id == self.main.id() {
            Ok(Bytes::from_string(self.main.text().to_owned()))
        } else {
            Err(FileError::AccessDenied)
        }
    }

    fn font(&self, index: usize) -> Option<Font> {
        FONTS.fonts.get(index).cloned()
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        Datetime::from_ymd(self.today.year(), self.today.month() as u8, self.today.day() as u8)
    }
}

/// Renders a template with its data to PDF bytes.
pub fn render(template: &str, data: &serde_json::Value, today: NaiveDate) -> anyhow::Result<Vec<u8>> {
    let world = Document {
        main: Source::new(file_id("/main.typ")?, template.to_owned()),
        data_id: file_id("/data.json")?,
        data: Bytes::new(serde_json::to_vec(data).context("data")?),
        today,
    };
    let compiled = typst::compile::<PagedDocument>(&world).output;
    // Typst keeps every step of every document it has set, to set the next one faster. Without this, a server that
    // makes payslips all day would hold them all in memory.
    typst::comemo::evict(5);
    let document =
        compiled.map_err(|errors| anyhow!("typst: {}", errors.iter().map(|e| e.message.to_string()).collect::<Vec<_>>().join("; ")))?;
    typst_pdf::pdf(&document, &typst_pdf::PdfOptions::default())
        .map_err(|errors| anyhow!("pdf: {}", errors.iter().map(|e| e.message.to_string()).collect::<Vec<_>>().join("; ")))
}

/// The font list of a document: Arabic first for Arabic, so that its punctuation and digits match the text.
pub fn fonts(arabic: bool) -> serde_json::Value {
    if arabic { serde_json::json!(["Noto Naskh Arabic", "Noto Sans"]) } else { serde_json::json!(["Noto Sans", "Noto Naskh Arabic"]) }
}
