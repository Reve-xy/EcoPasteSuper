use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

use image::{ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::clipboard::file_archive::{self, pack_files, unpack_files};
use crate::clipboard::{ClipboardPayload, ImagePayload, TextPayload};
use crate::db::formats::{ItemFormat, FORMAT_HTML, FORMAT_RTF};
use crate::db::models::{ClipboardItem, ClipboardKind, ClipboardSubKind};
use crate::settings::Capture;

use super::wire::{Kind, CONTENT_LIMIT};
use super::{Error, Result};

const MAX_IMAGE_PIXELS: u64 = 32_000_000;

fn file_paths(item: &ClipboardItem) -> impl Iterator<Item = &Path> {
    item.content
        .lines()
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

pub(super) fn check_files(item: &ClipboardItem) -> Result<()> {
    file_archive::check_files(file_paths(item)).map_err(archive_error)
}

#[derive(Serialize, Deserialize)]
struct TextContent {
    text: String,
    html: Option<String>,
    rtf: Option<String>,
}

pub(super) fn prepare(
    item: &ClipboardItem,
    formats: &[ItemFormat],
    image_path: Option<&Path>,
) -> Result<(Kind, Vec<u8>)> {
    match item.kind {
        ClipboardKind::Text => {
            let mut content = TextContent {
                text: item.search_text.as_ref().unwrap_or(&item.content).clone(),
                html: None,
                rtf: None,
            };
            for format in formats {
                let decoded = || String::from_utf8_lossy(&format.data).into_owned();
                match format.format.as_str() {
                    FORMAT_HTML => content.html = Some(decoded()),
                    FORMAT_RTF => content.rtf = Some(decoded()),
                    _ => {}
                }
            }
            match item.sub_kind {
                Some(ClipboardSubKind::Html) => content.html = Some(item.content.clone()),
                Some(ClipboardSubKind::Rtf) => content.rtf = Some(item.content.clone()),
                _ => content.text = item.content.clone(),
            }
            Ok((
                Kind::Text,
                serde_json::to_vec(&content).map_err(Error::internal)?,
            ))
        }
        ClipboardKind::Image => {
            let path = image_path.ok_or(Error::MissingContent)?;
            let file = File::open(path).map_err(|_| Error::MissingContent)?;
            let mut data = Vec::new();
            file.take(CONTENT_LIMIT as u64 + 1)
                .read_to_end(&mut data)
                .map_err(Error::internal)?;
            if data.len() > CONTENT_LIMIT {
                return Err(Error::TooLarge);
            }
            Ok((Kind::Image, data))
        }
        ClipboardKind::Files => Ok((
            Kind::Files,
            pack_files(file_paths(item)).map_err(archive_error)?,
        )),
    }
}

pub(super) struct Received {
    pub payload: ClipboardPayload,
    /// 下载目录先由 TempDir 持有，写库成功后再保留。
    pub download: Option<TempDir>,
}

pub(super) fn parse(
    kind: Kind,
    content: Vec<u8>,
    capture: &Capture,
    downloads: &Path,
) -> Result<Received> {
    let payload = match kind {
        Kind::Text => {
            let text: TextContent =
                serde_json::from_slice(&content).map_err(|_| Error::Unreadable)?;
            ClipboardPayload::Text(TextPayload {
                text: text.text,
                html: text.html,
                rtf: text.rtf,
            })
        }
        Kind::Image if capture.image => {
            if capture
                .max_image_bytes()
                .is_some_and(|limit| content.len() as u64 > limit)
            {
                return Err(Error::TooLarge);
            }
            let png = ImageReader::with_format(Cursor::new(&content), ImageFormat::Png);
            let (width, height) = png.into_dimensions().map_err(|_| Error::Unreadable)?;
            if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
                return Err(Error::TooLarge);
            }
            ImageReader::with_format(Cursor::new(&content), ImageFormat::Png)
                .decode()
                .map_err(|_| Error::Unreadable)?;
            ClipboardPayload::Image(ImagePayload {
                bytes: content,
                width,
                height,
            })
        }
        Kind::Files if capture.files => {
            let suffixes = crate::clipboard::file_exclusion_suffixes(capture);
            let (directory, paths) =
                unpack_files(content, downloads, capture.max_file_bytes(), &suffixes)
                    .map_err(archive_error)?;
            return Ok(Received {
                payload: ClipboardPayload::Files(paths.into()),
                download: Some(directory),
            });
        }
        _ => return Err(Error::Rejected),
    };
    Ok(Received {
        payload,
        download: None,
    })
}

fn archive_error(error: file_archive::Error) -> Error {
    match error {
        file_archive::Error::Unavailable => Error::MissingContent,
        file_archive::Error::Limit => Error::TooLarge,
        file_archive::Error::Invalid => Error::Unreadable,
        file_archive::Error::Excluded => Error::Rejected,
        file_archive::Error::Io(error) => Error::internal(error),
    }
}
