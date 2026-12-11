use serde::{de, Deserialize, Deserializer, Serialize};
use sqlx::{QueryBuilder, Sqlite};

use crate::db::models::{ClipboardItem, ClipboardKind, ClipboardSubKind};

const LANE_COUNT: usize = 2 * SyncCategory::ALL.len();
pub(crate) const ALL_LANES: u32 = (1 << LANE_COUNT) - 1;
pub(crate) const RICH_TEXT_LANES: u32 =
    (0b11 << SyncCategory::Html.row_start()) | (0b11 << SyncCategory::Rtf.row_start());
const FAVORITE_LANES: u32 = ALL_LANES & 0xAAAA_AAAA;
const LEGACY_LANE_COUNT: usize = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordRange {
    #[default]
    All,
    Categories,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncCategory {
    // This order is persisted in PullProgress. Add future categories at the end.
    PlainText,
    Html,
    Image,
    Url,
    Path,
    Color,
    Rtf,
    Markdown,
    Code,
    Email,
    Command,
    Files,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum LegacyGroup {
    Text,
    RichText,
    Image,
    Link,
    Files,
}

impl SyncCategory {
    pub(crate) const ALL: [Self; 12] = [
        Self::PlainText,
        Self::Html,
        Self::Image,
        Self::Url,
        Self::Path,
        Self::Color,
        Self::Rtf,
        Self::Markdown,
        Self::Code,
        Self::Email,
        Self::Command,
        Self::Files,
    ];

    /// Position of the category's normal/favorite pair in the persisted cursor array.
    const fn row_start(self) -> usize {
        2 * self as usize
    }

    /// Identify the old rule and cursor group that covered this exact content type.
    const fn legacy_group(self) -> LegacyGroup {
        match self {
            Self::PlainText
            | Self::Path
            | Self::Color
            | Self::Markdown
            | Self::Code
            | Self::Email
            | Self::Command => LegacyGroup::Text,
            Self::Html | Self::Rtf => LegacyGroup::RichText,
            Self::Image => LegacyGroup::Image,
            Self::Url => LegacyGroup::Link,
            Self::Files => LegacyGroup::Files,
        }
    }

    pub(crate) fn of(item: &ClipboardItem) -> Self {
        use ClipboardSubKind::*;
        match item.kind {
            ClipboardKind::Image => Self::Image,
            ClipboardKind::Files => Self::Files,
            ClipboardKind::Text => match item.sub_kind {
                None => Self::PlainText,
                Some(Html) => Self::Html,
                Some(Url) => Self::Url,
                Some(Path) => Self::Path,
                Some(Color) => Self::Color,
                Some(Rtf) => Self::Rtf,
                Some(Markdown) => Self::Markdown,
                Some(Code) => Self::Code,
                Some(Email) => Self::Email,
                Some(Command) => Self::Command,
            },
        }
    }

    /// SQL representation of the same classification used for imported and live items.
    fn columns(self) -> (ClipboardKind, Option<ClipboardSubKind>) {
        use ClipboardSubKind::*;
        let sub_kind = match self {
            Self::Image => return (ClipboardKind::Image, None),
            Self::Files => return (ClipboardKind::Files, None),
            Self::PlainText => None,
            Self::Html => Some(Html),
            Self::Url => Some(Url),
            Self::Path => Some(Path),
            Self::Color => Some(Color),
            Self::Rtf => Some(Rtf),
            Self::Markdown => Some(Markdown),
            Self::Code => Some(Code),
            Self::Email => Some(Email),
            Self::Command => Some(Command),
        };
        (ClipboardKind::Text, sub_kind)
    }

    pub(crate) fn default_for_device() -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|category| {
                matches!(
                    category.legacy_group(),
                    LegacyGroup::Text | LegacyGroup::Link
                )
            })
            .collect()
    }
}

/// Keep the coverage of saved navigation groups when loading older sync preferences.
pub(crate) fn deserialize_categories<'de, D>(deserializer: D) -> Result<Vec<SyncCategory>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StoredCategory {
        Exact(SyncCategory),
        Group(LegacyGroup),
    }

    let stored = Vec::<StoredCategory>::deserialize(deserializer)?;
    Ok(SyncCategory::ALL
        .into_iter()
        .filter(|category| {
            stored.iter().any(|selection| match selection {
                StoredCategory::Exact(exact) => exact == category,
                StoredCategory::Group(group) => *group == category.legacy_group(),
            })
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncScope {
    pub range: RecordRange,
    #[serde(deserialize_with = "deserialize_categories")]
    pub categories: Vec<SyncCategory>,
    pub favorites_only: bool,
    pub file_contents: bool,
}

impl Default for SyncScope {
    fn default() -> Self {
        Self {
            range: RecordRange::All,
            categories: SyncCategory::ALL.to_vec(),
            favorites_only: false,
            file_contents: false,
        }
    }
}

impl SyncScope {
    pub(crate) fn lanes(&self) -> u32 {
        let available = match self.range {
            RecordRange::All => ALL_LANES,
            RecordRange::Categories => self
                .categories
                .iter()
                .fold(0, |mask, category| mask | (0b11 << category.row_start())),
            RecordRange::Files => 0b11 << SyncCategory::Files.row_start(),
        };
        if self.favorites_only {
            available & FAVORITE_LANES
        } else {
            available
        }
    }

    pub(crate) fn file_lanes(&self) -> u8 {
        if self.file_contents {
            ((self.lanes() >> SyncCategory::Files.row_start()) & 0b11) as u8
        } else {
            0
        }
    }

    pub(crate) fn valid(&self) -> bool {
        self.range != RecordRange::Categories || !self.categories.is_empty()
    }
}

pub(crate) fn lane(item: &ClipboardItem) -> usize {
    SyncCategory::of(item).row_start() + usize::from(item.is_favorite)
}

/// Apply the same exact categories and favorite flags to local uploads and deletions.
pub(crate) fn append_filter(query: &mut QueryBuilder<Sqlite>, mask: u32) {
    if mask == ALL_LANES {
        return;
    }
    if mask == 0 {
        query.push(" AND 1 = 0");
        return;
    }
    let mut first = true;
    query.push(" AND (");
    for category in SyncCategory::ALL {
        let choices = (mask >> category.row_start()) & 0b11;
        if choices == 0 {
            continue;
        }
        if !first {
            query.push(" OR ");
        }
        first = false;
        let (kind, sub_kind) = category.columns();
        query.push("(kind = ").push_bind(kind);
        if let Some(sub_kind) = sub_kind {
            query.push(" AND sub_kind = ").push_bind(sub_kind);
        } else if kind == ClipboardKind::Text {
            query.push(" AND sub_kind IS NULL");
        }
        match choices {
            0b01 => {
                query.push(" AND is_favorite = 0");
            }
            0b10 => {
                query.push(" AND is_favorite = 1");
            }
            _ => {}
        }
        query.push(")");
    }
    query.push(")");
}

/// Track each category and favorite state separately so widening the range avoids replaying seen rows.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PullProgress {
    #[serde(deserialize_with = "deserialize_progress_rows")]
    rows: [Option<u64>; LANE_COUNT],
    files: [Option<u64>; 2],
}

/// Expand each legacy group cursor into the exact types it covered.
fn deserialize_progress_rows<'de, D>(deserializer: D) -> Result<[Option<u64>; LANE_COUNT], D::Error>
where
    D: Deserializer<'de>,
{
    let stored = Vec::<Option<u64>>::deserialize(deserializer)?;
    if stored.len() != LEGACY_LANE_COUNT {
        return stored.try_into().map_err(|rows: Vec<_>| {
            de::Error::invalid_length(rows.len(), &"10 or 24 sync cursors")
        });
    }

    let mut rows = [None; LANE_COUNT];
    for category in SyncCategory::ALL {
        let from = 2 * category.legacy_group() as usize;
        let to = category.row_start();
        rows[to..to + 2].copy_from_slice(&stored[from..from + 2]);
    }
    Ok(rows)
}

impl PullProgress {
    pub(crate) fn from_legacy(seq: Option<u64>) -> Self {
        Self {
            rows: [seq; LANE_COUNT],
            files: [None; 2],
        }
    }

    pub(crate) fn pending_rows(&self, mut rows: u32, seq: u64) -> u32 {
        for (index, cursor) in self.rows.iter().enumerate() {
            if cursor.is_some_and(|seen| seen >= seq) {
                rows &= !(1 << index);
            }
        }
        rows
    }

    pub(crate) fn pending(&self, scope: &SyncScope, seq: u64) -> (u32, u8) {
        let rows = self.pending_rows(scope.lanes(), seq);
        let mut files = scope.file_lanes();
        for (index, cursor) in self.files.iter().enumerate() {
            if cursor.is_some_and(|seen| seen >= seq) {
                files &= !(1 << index);
            }
        }
        (rows, files)
    }

    pub(crate) fn advance(&mut self, rows: u32, files: u8, seq: u64) {
        for (index, cursor) in self.rows.iter_mut().enumerate() {
            if rows & (1 << index) != 0 {
                *cursor = Some(seq);
            }
        }
        for (index, cursor) in self.files.iter_mut().enumerate() {
            if files & (1 << index) != 0 {
                *cursor = Some(seq);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_scope_preserves_old_group_coverage_and_saves_exact_keys() {
        let scope: SyncScope = serde_json::from_value(serde_json::json!({
            "range": "categories",
            "categories": ["text", "richText", "link", "code"],
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&scope).unwrap()["categories"],
            serde_json::json!([
                "plainText",
                "html",
                "url",
                "path",
                "color",
                "rtf",
                "markdown",
                "code",
                "email",
                "command"
            ])
        );
        assert!(scope.valid());
        let round_trip: SyncScope =
            serde_json::from_value(serde_json::to_value(&scope).unwrap()).unwrap();
        assert_eq!(round_trip, scope);
    }

    #[test]
    fn legacy_cursors_remain_covered_for_each_exact_category() {
        let progress: PullProgress = serde_json::from_value(serde_json::json!({
            "rows": [10, 11, 20, 21, 30, null, 40, 41, 50, 51],
            "files": [null, 49],
        }))
        .unwrap();
        assert_eq!(
            progress.rows,
            [
                Some(10),
                Some(11),
                Some(20),
                Some(21),
                Some(30),
                None,
                Some(40),
                Some(41),
                Some(10),
                Some(11),
                Some(10),
                Some(11),
                Some(20),
                Some(21),
                Some(10),
                Some(11),
                Some(10),
                Some(11),
                Some(10),
                Some(11),
                Some(10),
                Some(11),
                Some(50),
                Some(51),
            ]
        );
        let files = SyncScope {
            range: RecordRange::Files,
            favorites_only: true,
            file_contents: true,
            ..SyncScope::default()
        };
        assert_eq!(progress.pending(&files, 50), (0, 0b10));
        let round_trip: PullProgress =
            serde_json::from_value(serde_json::to_value(&progress).unwrap()).unwrap();
        assert_eq!(round_trip.rows, progress.rows);
        assert_eq!(round_trip.files, progress.files);
    }
}
