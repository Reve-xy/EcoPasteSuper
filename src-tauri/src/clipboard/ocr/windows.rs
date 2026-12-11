//! Windows 系统引擎 OCR：`Windows.Media.Ocr`（WinRT）。
//!
//! 系统组件随系统分发：免费、离线、图片不出本机。中文识别依赖系统语言包
//! （中文系统默认携带 zh-Hans 识别器）；引擎创建优先 zh-Hans（中英混排均可
//! 识别），失败时回退用户语言列表。
//!
//! WinRT 调用是同步阻塞的（`.join()` 等待 async 操作），调用方需在阻塞线程
//! 上执行（mod.rs 的 run_ocr_job 已用 spawn_blocking 包裹）。

use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapDecoder, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

/// 解码图片字节并做本地识别，返回按行拼接的文本（空行以 `\n` 分隔）。
/// 输入通常是 PNG；BitmapDecoder 按容器自动识别，JPEG 同样可识别。
/// 系统没有任何可用识别器（语言包未装）时返回错误。
pub fn recognize_bytes(bytes: &[u8]) -> anyhow::Result<String> {
    unsafe { recognize_windows(bytes).map_err(|err| anyhow::anyhow!("{err}")) }
}

unsafe fn recognize_windows(bytes: &[u8]) -> windows::core::Result<String> {
    let bitmap = decode_software_bitmap(bytes)?;
    let engine = create_engine()?;

    // 超过引擎支持尺寸的图直接跳过（识别必失败）。
    let max_dimension = OcrEngine::MaxImageDimension()?;
    if bitmap.PixelWidth()? > max_dimension as i32 || bitmap.PixelHeight()? > max_dimension as i32 {
        return Ok(String::new());
    }

    let result: OcrResult = engine.RecognizeAsync(&bitmap)?.join()?;

    let lines_view = result.Lines()?;
    let mut lines = Vec::new();
    for index in 0..lines_view.Size()? {
        let line = lines_view.GetAt(index)?;
        lines.push(line.Text()?.to_string());
    }

    Ok(lines.join("\n"))
}

/// 图片字节 → SoftwareBitmap（BGRA，OcrEngine 要求的输入格式）。
unsafe fn decode_software_bitmap(bytes: &[u8]) -> windows::core::Result<SoftwareBitmap> {
    let stream = InMemoryRandomAccessStream::new()?;
    let output = stream.GetOutputStreamAt(0)?;
    let writer = DataWriter::CreateDataWriter(&output)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.FlushAsync()?.join()?;

    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    decoder.GetSoftwareBitmapAsync()?.join()
}

/// 引擎选择：遍历系统已装的识别语言，优先中文系 tag（`zh-Hans-CN` 等，
/// `TryCreateFromLanguage` 要求与 `AvailableRecognizerLanguages` 精确匹配，
/// 写死 `zh-Hans` 会匹配失败而静默落到英文引擎），其次用户 profile 语言，
/// 最后第一个可用识别器。
unsafe fn create_engine() -> windows::core::Result<OcrEngine> {
    let available = OcrEngine::AvailableRecognizerLanguages()?;
    let size = available.Size()?;

    let mut chinese: Option<Language> = None;
    let mut first: Option<Language> = None;
    for index in 0..size {
        let lang = available.GetAt(index)?;
        if first.is_none() {
            first = Some(lang.clone());
        }
        if lang.LanguageTag()?.to_string().starts_with("zh") {
            chinese = Some(lang);
            break;
        }
    }

    if let Some(zh) = chinese {
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&zh) {
            return Ok(engine);
        }
    }
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    if let Some(lang) = first {
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
            return Ok(engine);
        }
    }

    Err(windows::core::Error::new(
        windows::core::HRESULT(-1),
        "no OCR language pack installed",
    ))
}
