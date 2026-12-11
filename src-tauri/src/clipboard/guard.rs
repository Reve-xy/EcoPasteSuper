//! 写回回环抑制。
//!
//! 应用自身写回剪贴板会触发 OS 监听，进而被当成一次新的
//! 复制再次入库，形成回环。写回前调用 [`WritebackGuard::suppress`] 登记将写入内容的
//! `content_hash`；监听回调读到内容后调用 [`WritebackGuard::should_skip`]，命中则跳过本次入库。
//!
//! 用 `content_hash` 比对而非简单布尔标记：避免「写回事件尚未到达就来了一次真实复制」
//! 误伤真实复制；同时带 TTL 兜底——若写回的内容与剪贴板现状完全相同（OS 可能不发变更事件），
//! 登记的指纹不会永久滞留导致后续同内容复制被吞。HTML/RTF 写回会同时写入纯文本回退，
//! 因此 guard 支持短期登记多个指纹。
//!
//! 指纹比对要先读出剪贴板内容才算得出来。所以 Windows 另外先按剪贴板序列号抑制：
//! 每次剪贴板内容变化序列号加一。写回期间，以及写回之后序列号没再变的那段时间
//! （剪贴板里就是自己写的那份内容），变更通知一律判为自身写回，不必读剪贴板。
//! 两道检查各管一段：系统给不出序列号时（返回 0），还有指纹兜底。
//!
//! 不能只拦一条通知：目标程序处理粘贴时，系统还会为同一份内容再发通知（实测粘贴进 Word
//! 一次会连发两条，序列号不变）。只拦一条的话，其余通知会把自己写回的内容重新读出来入库。

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 登记的写回指纹在多久内有效。写回后监听事件通常在毫秒级到达，
/// 给足冗余但不至于长到误吞后续的真实复制。
const SUPPRESS_TTL: Duration = Duration::from_secs(2);

pub struct WritebackGuard {
    pending: Mutex<Vec<Pending>>,
    /// Windows：自身写回的状态，见 [`SelfWrite`]。
    #[cfg(target_os = "windows")]
    self_write: Mutex<SelfWrite>,
}

struct Pending {
    content_hash: String,
    at: Instant,
}

/// Windows 自身写回的状态。
#[cfg(target_os = "windows")]
#[derive(Default)]
struct SelfWrite {
    /// 正在写剪贴板：这期间到达的通知都属于这次写回。
    in_progress: bool,
    /// 写回结束时的剪贴板序列号。之后序列号没变，剪贴板里就还是自己写的那份内容。
    written_sequence: Option<u32>,
}

/// 一次写回的范围：存活期间监听回调跳过所有变更，离开作用域时登记当时的剪贴板序列号。
/// 写回中途用 `?` 提前返回也会走到 Drop，状态不会卡在「正在写」。
pub struct SelfWriteScope<'a> {
    guard: &'a WritebackGuard,
}

impl Default for WritebackGuard {
    fn default() -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            #[cfg(target_os = "windows")]
            self_write: Mutex::new(SelfWrite::default()),
        }
    }
}

impl WritebackGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 写回剪贴板前登记将写入内容的 `content_hash`。
    pub fn suppress(&self, content_hash: String) {
        let mut pending = self.pending.lock().expect("writeback guard poisoned");
        pending.retain(|p| p.at.elapsed() <= SUPPRESS_TTL);
        pending.push(Pending {
            content_hash,
            at: Instant::now(),
        });
    }

    /// 监听回调判断本次变更是否为自身写回所致：命中登记指纹（且未过期）则返回 `true`
    /// 并消费掉登记；否则返回 `false`。过期的登记顺带清理。
    pub fn should_skip(&self, content_hash: &str) -> bool {
        let mut pending = self.pending.lock().expect("writeback guard poisoned");
        pending.retain(|p| p.at.elapsed() <= SUPPRESS_TTL);

        let Some(index) = pending.iter().position(|p| p.content_hash == content_hash) else {
            return false;
        };
        pending.remove(index);

        true
    }

    /// 写回剪贴板前调用，把写回过程包起来：`let _scope = guard.begin_self_write();`
    pub fn begin_self_write(&self) -> SelfWriteScope<'_> {
        #[cfg(target_os = "windows")]
        {
            self.self_write_slot().in_progress = true;
        }

        SelfWriteScope { guard: self }
    }

    /// 监听回调在读剪贴板之前调用：剪贴板里还是自己刚写回的内容时返回 `true`。
    #[cfg(target_os = "windows")]
    pub fn should_skip_current_sequence(&self) -> bool {
        let current = self.clipboard_sequence();
        let mut state = self.self_write_slot();

        should_skip_sequence(&mut state, current)
    }

    /// 非 Windows 平台没有剪贴板序列号，不在这里抑制。
    #[cfg(not(target_os = "windows"))]
    pub fn should_skip_current_sequence(&self) -> bool {
        false
    }

    #[cfg(target_os = "windows")]
    fn self_write_slot(&self) -> std::sync::MutexGuard<'_, SelfWrite> {
        self.self_write
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 当前剪贴板序列号；没有剪贴板访问权限时系统返回 0，视为拿不到。
    #[cfg(target_os = "windows")]
    fn clipboard_sequence(&self) -> Option<u32> {
        use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;

        let sequence = unsafe { GetClipboardSequenceNumber() };

        (sequence != 0).then_some(sequence)
    }

    /// 单测用：直接写入已登记的序列号。
    #[cfg(all(test, target_os = "windows"))]
    fn record_sequence_for_test(&self, sequence: u32) {
        self.self_write_slot().written_sequence = Some(sequence);
    }

    /// 单测用：读取已登记的序列号。
    #[cfg(all(test, target_os = "windows"))]
    fn recorded_sequence_for_test(&self) -> Option<u32> {
        self.self_write_slot().written_sequence
    }

    /// 单测用：是否处于「正在写」。
    #[cfg(all(test, target_os = "windows"))]
    fn is_in_progress_for_test(&self) -> bool {
        self.self_write_slot().in_progress
    }

    /// 单测用：按监听回调的规则判断给定序列号是否跳过。
    #[cfg(all(test, target_os = "windows"))]
    fn should_skip_sequence_for_test(&self, current: Option<u32>) -> bool {
        let mut state = self.self_write_slot();

        should_skip_sequence(&mut state, current)
    }

    /// 单测用：直接塞一条已过期登记。
    #[cfg(test)]
    fn suppress_expired_for_test(&self, content_hash: String) {
        let mut pending = self.pending.lock().expect("writeback guard poisoned");
        pending.push(Pending {
            content_hash,
            at: Instant::now() - SUPPRESS_TTL - Duration::from_millis(1),
        });
    }

    /// 单测用：返回当前登记数量。
    #[cfg(test)]
    fn pending_len_for_test(&self) -> usize {
        let pending = self.pending.lock().expect("writeback guard poisoned");

        pending.len()
    }
}

impl Drop for SelfWriteScope<'_> {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            let sequence = self.guard.clipboard_sequence();
            let mut state = self.guard.self_write_slot();

            state.in_progress = false;
            state.written_sequence = sequence;
        }

        #[cfg(not(target_os = "windows"))]
        let _ = self.guard;
    }
}

/// 按剪贴板序列号判断一次变更是否为自身写回。
#[cfg(target_os = "windows")]
fn should_skip_sequence(state: &mut SelfWrite, current: Option<u32>) -> bool {
    if state.in_progress {
        return true;
    }

    let Some(written) = state.written_sequence else {
        return false;
    };
    if current == Some(written) {
        return true;
    }

    // 序列号变了，剪贴板里已经是别的内容，登记作废。
    state.written_sequence = None;

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_once_then_resets() {
        let guard = WritebackGuard::new();
        guard.suppress("hash-a".to_owned());

        assert!(guard.should_skip("hash-a"));
        // 登记已消费，同内容的下一次（真实复制）不再被吞。
        assert!(!guard.should_skip("hash-a"));
    }

    #[test]
    fn supports_multiple_pending_hashes() {
        let guard = WritebackGuard::new();
        guard.suppress("hash-a".to_owned());
        guard.suppress("hash-b".to_owned());

        assert!(guard.should_skip("hash-a"));
        assert!(guard.should_skip("hash-b"));
        assert_eq!(guard.pending_len_for_test(), 0);
    }

    #[test]
    fn does_not_skip_unrelated_content() {
        let guard = WritebackGuard::new();
        guard.suppress("hash-a".to_owned());

        // 写回事件未到，先来了一次别的真实复制 → 不该被吞，登记仍在。
        assert!(!guard.should_skip("hash-b"));
        assert!(guard.should_skip("hash-a"));
    }

    #[test]
    fn expired_suppression_is_ignored() {
        let guard = WritebackGuard::new();
        guard.suppress_expired_for_test("hash-a".to_owned());

        assert!(!guard.should_skip("hash-a"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn unchanged_sequence_is_skipped_for_every_notification() {
        let guard = WritebackGuard::new();
        guard.record_sequence_for_test(42);

        // 目标程序处理粘贴时，系统会为同一份内容连发通知：每一条都要跳过。
        assert!(guard.should_skip_sequence_for_test(Some(42)));
        assert!(guard.should_skip_sequence_for_test(Some(42)));
        assert!(guard.should_skip_sequence_for_test(Some(42)));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn sequence_overtaken_by_another_copy_is_not_skipped() {
        let guard = WritebackGuard::new();
        guard.record_sequence_for_test(42);

        // 写回之后剪贴板又被真实复制改写：不命中，登记随之作废。
        assert!(!guard.should_skip_sequence_for_test(Some(43)));
        assert_eq!(guard.recorded_sequence_for_test(), None);
        assert!(!guard.should_skip_sequence_for_test(Some(42)));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn changes_during_a_write_are_skipped() {
        let guard = WritebackGuard::new();
        {
            let _scope = guard.begin_self_write();

            assert!(guard.is_in_progress_for_test());
            // 写回过程中的通知一律跳过，不论序列号是多少。
            assert!(guard.should_skip_sequence_for_test(Some(7)));
        }

        // 写回结束：登记当时的序列号，之后序列号不变的通知都跳过。
        assert!(!guard.is_in_progress_for_test());
        let sequence = guard
            .recorded_sequence_for_test()
            .expect("sequence recorded");

        assert!(guard.should_skip_sequence_for_test(Some(sequence)));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn write_scope_ends_when_the_write_fails() {
        fn failing_write(guard: &WritebackGuard) -> Result<(), ()> {
            let _scope = guard.begin_self_write();

            Err(())
        }

        let guard = WritebackGuard::new();

        assert!(failing_write(&guard).is_err());
        // 中途出错也要走出「正在写」，否则之后所有复制都会被吞。
        assert!(!guard.is_in_progress_for_test());
        assert!(guard.recorded_sequence_for_test().is_some());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn unreadable_sequence_is_not_skipped_and_clears_the_record() {
        let guard = WritebackGuard::new();
        guard.record_sequence_for_test(42);

        assert!(!guard.should_skip_sequence_for_test(None));
        assert!(!guard.should_skip_sequence_for_test(Some(42)));
    }
}
