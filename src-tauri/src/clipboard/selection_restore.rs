//! 微信上的取词工具可能暂时写入一段文本，然后恢复原剪贴板。

use std::time::{Duration, Instant};
use tokio::sync::oneshot;

use super::payload::ClipboardPayload;
use crate::db::items::content_hash;
use crate::db::models::{ClipboardItem, ClipboardKind};

const RESTORE_WINDOW: Duration = Duration::from_millis(350);

#[derive(Clone, Copy)]
pub(super) struct ClipboardInput {
    owner: u32,
    copy_key_down: bool,
}

/// 当前已在微信复现此取词行为。其他前台应用的复制直接入库。
pub(super) fn is_wechat(app_id: &str) -> bool {
    app_id.rsplit(['/', '\\']).next().is_some_and(|name| {
        name.eq_ignore_ascii_case("Weixin.exe") || name.eq_ignore_ascii_case("WeChat.exe")
    })
}

struct Fingerprint {
    primary: String,
    plain: Option<String>,
    has_rich_text: bool,
}

impl Fingerprint {
    fn capture(item: &ClipboardItem, payload: &ClipboardPayload) -> Self {
        let (plain, has_rich_text) = match payload {
            ClipboardPayload::Text(text) => (
                (!text.text.is_empty()).then(|| text_hash(&text.text)),
                text.html.is_some() || text.rtf.is_some(),
            ),
            _ => (None, false),
        };
        Self {
            primary: item.content_hash.clone(),
            plain,
            has_rich_text,
        }
    }

    /// 一些取词工具还原时只写纯文本。两个富文本版本仍要求原格式内容一致。
    fn matches(&self, previous: &Self) -> bool {
        self.primary == previous.primary
            || ((!self.has_rich_text || !previous.has_rich_text)
                && self.plain.is_some()
                && self.plain == previous.plain)
    }
}

fn text_hash(text: &str) -> String {
    content_hash(ClipboardKind::Text, text)
}

struct PendingSelection {
    previous: Fingerprint,
    owner: u32,
    deadline: Instant,
    cancel: oneshot::Sender<()>,
}

#[derive(Default)]
pub(super) struct SelectionRestore {
    last: Option<Fingerprint>,
    pending: Option<PendingSelection>,
}

pub(super) enum CaptureDecision {
    Save,
    Skip,
    Wait(Instant, oneshot::Receiver<()>),
}

impl CaptureDecision {
    /// 只在观察到恢复之前的指纹后取消。超时或下一次正常写入时照常收录。
    pub(super) async fn should_save(self) -> bool {
        match self {
            Self::Save => true,
            Self::Skip => false,
            Self::Wait(deadline, cancel) => !matches!(
                tokio::time::timeout_at(deadline.into(), cancel).await,
                Ok(Ok(()))
            ),
        }
    }
}

impl SelectionRestore {
    /// 鼠标移动和模拟按键都会改变 GetLastInputInfo。仅在等待还原时检查是否按着复制或剪切快捷键。
    pub(super) fn sample_input(&self) -> Option<ClipboardInput> {
        use winapi::um::winuser::{
            GetAsyncKeyState, GetClipboardOwner, GetWindowThreadProcessId, VK_CONTROL, VK_INSERT,
        };

        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(GetClipboardOwner(), &mut owner);
            if owner == 0 {
                return None;
            }

            let copy_key_down = self.pending.is_some()
                && GetAsyncKeyState(VK_CONTROL) < 0
                && [i32::from(b'C'), i32::from(b'X'), VK_INSERT]
                    .into_iter()
                    .any(|key| GetAsyncKeyState(key) < 0);
            Some(ClipboardInput {
                owner,
                copy_key_down,
            })
        }
    }

    /// 开始监听时记住当前文本，启动前已有的剪贴板内容无需再入库。
    pub(super) fn with_current_text(text: &str) -> Self {
        let primary = text_hash(text);
        Self {
            last: Some(Fingerprint {
                plain: Some(primary.clone()),
                primary,
                has_rich_text: false,
            }),
            pending: None,
        }
    }

    /// 同一所有者短时写回原内容时，跳过临时选区与恢复事件。其他复制仍保留。
    pub(super) fn observe(
        &mut self,
        item: &ClipboardItem,
        payload: &ClipboardPayload,
        input: Option<ClipboardInput>,
        wechat: bool,
        now: Instant,
    ) -> CaptureDecision {
        let fingerprint = Fingerprint::capture(item, payload);
        let restored = self.pending.take().is_some_and(|pending| {
            now < pending.deadline
                && input.is_some_and(|input| input.owner == pending.owner && !input.copy_key_down)
                && fingerprint.matches(&pending.previous)
                && pending.cancel.send(()).is_ok()
        });
        if restored {
            self.last = Some(fingerprint);
            log::debug!("clipboard watcher: ignored temporary selection and restoration");
            return CaptureDecision::Skip;
        }

        let changed = self
            .last
            .as_ref()
            .is_some_and(|previous| !fingerprint.matches(previous));
        let previous = self.last.replace(fingerprint);
        if let (Some(input), Some(previous)) = (input, previous) {
            if wechat && changed && matches!(payload, ClipboardPayload::Text(_)) {
                let deadline = now + RESTORE_WINDOW;
                let (cancel, wait) = oneshot::channel();
                self.pending = Some(PendingSelection {
                    previous,
                    owner: input.owner,
                    deadline,
                    cancel,
                });
                return CaptureDecision::Wait(deadline, wait);
            }
        }
        CaptureDecision::Save
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{build_item, ImageStore, TextPayload};
    use crate::db::items::{find_item_by_id, query_items, upsert_item};
    use crate::db::test_support::memory_pool;

    const WECHAT_OWNER: ClipboardInput = ClipboardInput {
        owner: 41,
        copy_key_down: false,
    };

    /// Simulates the watcher: each event already has its own captured payload.
    fn capture(
        store: &ImageStore,
        text: &str,
        html: Option<&str>,
    ) -> (ClipboardItem, ClipboardPayload) {
        let payload = ClipboardPayload::Text(TextPayload {
            text: text.to_owned(),
            html: html.map(str::to_owned),
            rtf: None,
        });
        let item = build_item(store, &payload).unwrap().unwrap();
        (item, payload)
    }

    #[tokio::test]
    async fn temporary_wechat_text_and_restoration_do_not_touch_history() {
        let pool = memory_pool().await;
        let files = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(files.path().to_owned());
        let now = Instant::now();
        let mut state = SelectionRestore::default();
        let (original, original_payload) = capture(&store, "original", Some("<b>original</b>"));
        assert!(
            state
                .observe(&original, &original_payload, None, false, now)
                .should_save()
                .await
        );
        upsert_item(&pool, &original).await.unwrap();

        let (selection, selected_payload) = capture(&store, "temporary", Some("<i>temporary</i>"));
        let (restored, restored_payload) = capture(&store, "original", None);
        let candidate = state.observe(
            &selection,
            &selected_payload,
            Some(ClipboardInput {
                copy_key_down: true,
                ..WECHAT_OWNER
            }),
            true,
            now,
        );
        let restore = state.observe(
            &restored,
            &restored_payload,
            Some(WECHAT_OWNER),
            false,
            now + Duration::from_millis(125),
        );

        for (decision, item) in [(candidate, selection), (restore, restored)] {
            if decision.should_save().await {
                upsert_item(&pool, &item).await.unwrap();
            }
        }

        let rows = query_items(&pool, &Default::default()).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, original.id);
        assert_eq!(rows[0].use_count, 1);
        assert_eq!(rows[0].updated_at, original.updated_at);
        let saved = find_item_by_id(&pool, &original.id).await.unwrap().unwrap();
        assert_eq!(saved.content, original.content);
    }

    #[tokio::test]
    async fn handles_selection_immediately_after_watcher_start() {
        let files = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(files.path().to_owned());
        let mut state = SelectionRestore::with_current_text("original");
        let now = Instant::now();
        let (selection, selected_payload) = capture(&store, "temporary", None);
        let (restored, restored_payload) = capture(&store, "original", Some("<b>original</b>"));
        let candidate = state.observe(&selection, &selected_payload, Some(WECHAT_OWNER), true, now);
        let restore = state.observe(
            &restored,
            &restored_payload,
            Some(WECHAT_OWNER),
            true,
            now + Duration::from_millis(97),
        );
        assert!(!candidate.should_save().await && !restore.should_save().await);
    }

    #[tokio::test]
    async fn manual_copy_different_owner_or_late_restoration_preserves_both_copies() {
        let files = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(files.path().to_owned());
        let (candidate, selected_payload) = capture(&store, "different text", None);
        let (original, original_payload) = capture(&store, "original", None);
        let now = Instant::now();

        for (input, elapsed) in [
            (
                Some(ClipboardInput {
                    copy_key_down: true,
                    ..WECHAT_OWNER
                }),
                Duration::from_millis(50),
            ),
            (
                Some(ClipboardInput {
                    owner: 42,
                    ..WECHAT_OWNER
                }),
                Duration::from_millis(50),
            ),
            (None, Duration::from_millis(50)),
            (Some(WECHAT_OWNER), RESTORE_WINDOW),
        ] {
            let mut state = SelectionRestore::with_current_text("original");
            let first = state.observe(&candidate, &selected_payload, Some(WECHAT_OWNER), true, now);
            let second = state.observe(&original, &original_payload, input, true, now + elapsed);
            assert!(first.should_save().await && second.should_save().await);
        }
    }

    #[tokio::test]
    async fn rapid_distinct_copies_including_different_rich_text_are_preserved() {
        let files = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(files.path().to_owned());
        let now = Instant::now();
        let (first, first_payload) = capture(&store, "original", Some("<b>original</b>"));
        let (second, second_payload) = capture(&store, "another value", None);
        let (third, third_payload) = capture(&store, "original", Some("<i>original</i>"));
        let mut state = SelectionRestore::default();

        let first = state.observe(&first, &first_payload, None, false, now);
        let second = state.observe(&second, &second_payload, Some(WECHAT_OWNER), true, now);
        let third = state.observe(&third, &third_payload, Some(WECHAT_OWNER), true, now);
        assert!(
            first.should_save().await && second.should_save().await && third.should_save().await
        );
    }

    #[tokio::test]
    async fn a_single_normal_wechat_copy_is_saved_when_no_restore_arrives() {
        let files = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(files.path().to_owned());
        let (item, payload) = capture(&store, "normal WeChat copy", None);
        let mut state = SelectionRestore::with_current_text("original");
        let decision = state.observe(&item, &payload, Some(WECHAT_OWNER), true, Instant::now());
        assert!(decision.should_save().await);
    }
}
