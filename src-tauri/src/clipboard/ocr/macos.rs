//! macOS 系统引擎 OCR：Vision framework（`VNRecognizeTextRequest`）。
//!
//! 系统组件随系统分发：免费、离线、图片不出本机。中文识别需要 macOS 13+
//!（Vision 的中文语言支持）；旧系统上执行时返回错误，调用方记日志降级。
//!
//! Vision 没有 Rust 官方绑定，这里用 objc2 手写最小绑定面：仅覆盖
//! 「NSData → VNImageRequestHandler → VNRecognizeTextRequest → 文本」链路。
//! `performRequests` 同步阻塞，调用方需在阻塞线程执行。
//!
//! 注：macOS 侧无法在 Windows 开发机交叉编译验证（objc2 build script 需要
//! Apple 工具链），首次在 Mac 上构建时需关注此文件的编译结果。

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{extern_class, msg_send, mutaten, ns_string, ClassType};
use objc2_foundation::{NSArray, NSData, NSError, NSString};

extern_class!(
    /// `VNImageRequestHandler`：持有一张图并执行一组识别请求。
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub(crate) struct VNImageRequestHandler;

    unsafe impl ClassType for VNImageRequestHandler {
        type Super = NSObject;
        type Mutability = mutaten::Mutable;
    }
);

extern_class!(
    /// `VNRecognizeTextRequest`：图文识别请求，结果从 `results` 属性读取。
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub(crate) struct VNRecognizeTextRequest;

    unsafe impl ClassType for VNRecognizeTextRequest {
        type Super = NSObject;
        type Mutability = mutaten::Mutable;
    }
);

extern_class!(
    /// `VNRecognizedText`：识别文本候选，`string` 为首选文本。
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub(crate) struct VNRecognizedText;

    unsafe impl ClassType for VNRecognizedText {
        type Super = NSObject;
        type Mutability = mutaten::Mutable;
    }
);

/// 识别语言：中文优先（覆盖中英混排），英文兜底。
const RECOGNITION_LANGUAGES: [&str; 2] = ["zh-Hans", "en-US"];

/// Vision 的 Accurate 档识别等级。
const RECOGNITION_LEVEL_ACCURATE: i64 = 1;

/// 解码图片字节并做本地识别，返回按行拼接的文本。
/// 输入通常是 PNG；Vision 按容器自动识别常见格式。
pub fn recognize_bytes(bytes: &[u8]) -> anyhow::Result<String> {
    unsafe { recognize_macos(bytes).map_err(anyhow::Error::msg) }
}

unsafe fn recognize_macos(bytes: &[u8]) -> Result<String, String> {
    let data = NSData::with_bytes(bytes);
    let handler = new_handler_with_data(&data)?;
    let request = new_text_request()?;

    let request_obj: Retained<AnyObject> = Retained::cast(request.clone());
    let requests = NSArray::from_retained_slice(&[request_obj]);

    let mut error: *mut NSError = std::ptr::null_mut();
    let ok: bool = msg_send![&*handler, performRequests: &*requests, error: &mut error];
    if !ok {
        let reason = if error.is_null() {
            "vision performRequests failed".to_owned()
        } else {
            let description: Retained<NSString> = msg_send![&*error, localizedDescription];
            description.to_string()
        };

        return Err(reason);
    }

    // results 是 NSArray<VNRecognizedTextObservation *>，上转到 AnyObject 遍历。
    let results: Option<Retained<NSArray<AnyObject>>> = msg_send![&*request, results];
    let Some(results) = results else {
        return Ok(String::new());
    };

    let mut lines = Vec::new();
    for index in 0..results.len() {
        let observation = results.objectAtIndex(index);

        // topCandidates: 返回 NSArray<VNRecognizedText *>，取首个候选的 string。
        let candidates: Option<Retained<NSArray<AnyObject>>> =
            msg_send![&*observation, topCandidates: 1usize];
        let Some(candidates) = candidates else {
            continue;
        };
        if candidates.len() == 0 {
            continue;
        }

        let text: Retained<NSString> = msg_send![&*candidates.objectAtIndex(0), string];
        lines.push(text.to_string());
    }

    Ok(lines.join("\n"))
}

/// `VNImageRequestHandler initWithData:options:`（options 传 nil）。
unsafe fn new_handler_with_data(data: &NSData) -> Result<Retained<VNImageRequestHandler>, String> {
    let handler: Option<Retained<VNImageRequestHandler>> = msg_send![
        VNImageRequestHandler::alloc(),
        initWithData: data,
        options: Option::<&AnyObject>::None,
    ];

    handler.ok_or_else(|| "vision: init image request handler failed".to_owned())
}

/// `VNRecognizeTextRequest initWithCompletionHandler:`（completion 传 nil：
/// performRequests 同步返回后直接读 results，无需回调），Accurate 档 + 中英语言。
unsafe fn new_text_request() -> Result<Retained<VNRecognizeTextRequest>, String> {
    let request: Option<Retained<VNRecognizeTextRequest>> = msg_send![
        VNRecognizeTextRequest::alloc(),
        initWithCompletionHandler: Option::<&AnyObject>::None,
    ];
    let request = request.ok_or_else(|| "vision: init text request failed".to_owned())?;

    let _: () = msg_send![&*request, setRecognitionLevel: RECOGNITION_LEVEL_ACCURATE];
    let languages: Vec<&NSString> = RECOGNITION_LANGUAGES
        .iter()
        .map(|lang| {
            return ns_string!(lang);
        })
        .collect();
    let language_array = NSArray::from_slice(&languages);
    let _: () = msg_send![&*request, setRecognitionLanguages: &*language_array];

    Ok(request)
}
