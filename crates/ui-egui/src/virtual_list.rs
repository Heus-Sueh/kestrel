//! Variable-height message virtualization cache for 1,000+ message conversations.
//!
//! Uses measured per-message heights combined with a deterministic estimator for
//! unmeasured rows, binary-searching only the visible viewport slice (+ small overscan)
//! so streaming and scrolling stay O(visible messages) per frame with zero idle repaints.

use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;

use kestrel_core::domain::{
    ConversationId, MessageBranchInfo, MessageId, MessageRole, MessageStatus,
};

use crate::state::MessageUiEntry;

const OVERSCAN_ITEMS: usize = 2;
const MIN_ROW_HEIGHT: f32 = 28.0;

/// Layout context key; changes invalidate cached measured row heights cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualLayoutKey {
    pub conversation_id: Option<ConversationId>,
    pub width_bucket_px: u32,
    pub font_scale_centis: u32,
    pub dark_mode: bool,
}

impl VirtualLayoutKey {
    #[must_use]
    pub fn new(
        conversation_id: Option<ConversationId>,
        col_width: f32,
        font_scale: f32,
        dark_mode: bool,
    ) -> Self {
        let width_bucket_px = ((col_width.max(100.0) / 4.0).round() as u32) * 4;
        let font_scale_centis = (font_scale.clamp(0.5, 3.0) * 100.0).round() as u32;
        Self {
            conversation_id,
            width_bucket_px,
            font_scale_centis,
            dark_mode,
        }
    }
}

/// Content/interaction state signature that determines whether a measured row height is still valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageHeightSig {
    pub content_revision: u64,
    pub reasoning_expanded: bool,
    pub has_reasoning: bool,
    pub editing: bool,
    pub has_branch_bar: bool,
    pub is_error: bool,
    pub is_stopped: bool,
    pub has_usage: bool,
}

#[derive(Debug, Clone, Copy)]
struct MeasuredRow {
    sig: MessageHeightSig,
    height: f32,
}

/// Cumulative vertical layout plan for a single frame of `VirtualMessageList`.
#[derive(Debug, Clone)]
pub struct VirtualLayoutPlan {
    offsets: Vec<f32>,
    sigs: Vec<MessageHeightSig>,
}

impl VirtualLayoutPlan {
    /// Total estimated/measured height of all messages in the thread.
    #[must_use]
    pub fn total_height(&self) -> f32 {
        self.offsets.last().copied().unwrap_or(0.0)
    }

    /// Returns the inclusive range of message indices intersecting `viewport_min_y..=viewport_max_y`
    /// (in scroll-area content coordinates, offset by `top_pad`), expanded by overscan.
    #[must_use]
    pub fn visible_range(
        &self,
        viewport_min_y: f32,
        viewport_max_y: f32,
        top_pad: f32,
        pin_bottom: bool,
    ) -> Option<RangeInclusive<usize>> {
        let count = self.sigs.len();
        if count == 0 {
            return None;
        }
        if count <= 8 {
            return Some(0..=(count - 1));
        }

        let local_min = (viewport_min_y - top_pad).max(0.0);
        let local_max = (viewport_max_y - top_pad).max(local_min + 1.0);

        // First index whose bottom edge (`offsets[i + 1]`) is > `local_min`.
        let first_visible = self.offsets[1..]
            .partition_point(|&bottom| bottom <= local_min)
            .min(count - 1);
        // First index whose top edge (`offsets[i]`) is >= `local_max`.
        let last_exclusive = self.offsets[..count]
            .partition_point(|&top| top < local_max)
            .clamp(first_visible + 1, count);

        let mut start = first_visible.saturating_sub(OVERSCAN_ITEMS);
        let mut end = (last_exclusive - 1 + OVERSCAN_ITEMS).min(count - 1);

        if pin_bottom && end + 1 < count {
            // Dynamically expand backward until the trailing slice covers the full viewport height + overscan.
            let viewport_h = (viewport_max_y - viewport_min_y).max(1.0);
            let total_h = self.offsets[count];
            let mut tail_start = count - 1;
            while tail_start > 0 && (total_h - self.offsets[tail_start]) < viewport_h {
                tail_start -= 1;
            }
            start = tail_start.saturating_sub(OVERSCAN_ITEMS);
            end = count - 1;
        }

        Some(start..=end)
    }

    /// Exact vertical space to skip above `first_idx`.
    #[must_use]
    pub fn top_spacer(&self, first_idx: usize) -> f32 {
        self.offsets.get(first_idx).copied().unwrap_or(0.0).max(0.0)
    }

    /// Exact vertical space to reserve below `last_idx`.
    #[must_use]
    pub fn bottom_spacer(&self, last_idx: usize) -> f32 {
        let total = self.total_height();
        let after_last = self.offsets.get(last_idx + 1).copied().unwrap_or(total);
        (total - after_last).max(0.0)
    }

    /// Returns the height signature computed for item `idx`.
    #[must_use]
    pub fn sig(&self, idx: usize) -> MessageHeightSig {
        self.sigs[idx]
    }
}

/// Persistent per-conversation measured height cache for `VirtualMessageList`.
#[derive(Debug, Default)]
pub struct VirtualMessageListCache {
    key: Option<VirtualLayoutKey>,
    measured: HashMap<MessageId, MeasuredRow>,
    last_rendered_count: usize,
    last_total_count: usize,
}

impl VirtualMessageListCache {
    /// Prepares cumulative Y offsets for `messages`, invalidating cached heights when layout key changes.
    pub fn prepare(
        &mut self,
        key: VirtualLayoutKey,
        messages: &[MessageUiEntry],
        editing_id: Option<&MessageId>,
        branch_siblings: &BTreeMap<MessageId, MessageBranchInfo>,
        col_width: f32,
        font_scale: f32,
    ) -> VirtualLayoutPlan {
        if self.key.as_ref() != Some(&key) {
            self.measured.clear();
            self.key = Some(key);
        }

        let mut offsets = Vec::with_capacity(messages.len() + 1);
        let mut sigs = Vec::with_capacity(messages.len());
        let mut cursor_y = 0.0_f32;
        offsets.push(0.0);

        for entry in messages {
            let sig = MessageHeightSig {
                content_revision: entry.content_revision,
                reasoning_expanded: entry.reasoning_expanded,
                has_reasoning: entry
                    .message
                    .reasoning
                    .as_ref()
                    .is_some_and(|r| !r.is_empty()),
                editing: editing_id == Some(&entry.message.id),
                has_branch_bar: branch_siblings.contains_key(&entry.message.id),
                is_error: entry.message.status == MessageStatus::Error,
                is_stopped: entry.message.status == MessageStatus::Stopped,
                has_usage: entry.message.usage.is_some(),
            };
            let h = match self.measured.get(&entry.message.id) {
                Some(row) if row.sig == sig => row.height,
                _ => estimate_message_height(entry, sig, col_width, font_scale),
            };
            cursor_y += h;
            offsets.push(cursor_y);
            sigs.push(sig);
        }

        self.last_total_count = messages.len();
        VirtualLayoutPlan { offsets, sigs }
    }

    /// Records the actual laid-out height for `message_id` after painting it in the viewport.
    pub fn record_measured(&mut self, message_id: MessageId, sig: MessageHeightSig, height: f32) {
        let clamped = height.max(MIN_ROW_HEIGHT);
        self.measured.insert(
            message_id,
            MeasuredRow {
                sig,
                height: clamped,
            },
        );
    }

    /// Records the rendered item count for diagnostics and virtualization tests.
    pub fn record_frame_counts(&mut self, rendered: usize, total: usize) {
        self.last_rendered_count = rendered;
        self.last_total_count = total;
    }

    /// Retains measured entries only for messages currently present in the active thread.
    pub fn retain_messages(&mut self, active_ids: &std::collections::HashSet<MessageId>) {
        self.measured.retain(|id, _| active_ids.contains(id));
    }

    /// Number of messages actually laid out on the most recent frame.
    #[must_use]
    pub fn last_rendered_count(&self) -> usize {
        self.last_rendered_count
    }

    /// Total messages in the active conversation on the most recent frame.
    #[must_use]
    pub fn last_total_count(&self) -> usize {
        self.last_total_count
    }
}

fn estimate_message_height(
    entry: &MessageUiEntry,
    sig: MessageHeightSig,
    col_width: f32,
    font_scale: f32,
) -> f32 {
    let scale = font_scale.clamp(0.85, 1.60);
    let line_h = 21.0 * scale;
    let effective_width = if entry.message.role == MessageRole::User {
        (col_width * 0.82 - 32.0).max(160.0)
    } else {
        (col_width - 12.0).max(160.0)
    };
    let chars_per_line = (effective_width / (7.6 * scale)).max(16.0);

    let mut lines = 0.0_f32;
    let mut fence_blocks = 0.0_f32;
    let mut in_fence = false;
    for raw_line in entry.message.content.split('\n') {
        if raw_line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            if in_fence {
                fence_blocks += 1.0;
            }
            continue;
        }
        let char_count = raw_line.chars().count() as f32;
        lines += (char_count / chars_per_line).ceil().max(1.0);
    }
    if entry.message.content.is_empty() {
        lines = 1.0;
    }

    let mut height = lines * line_h + fence_blocks * (44.0 * scale);
    // Chrome: bubble padding / header / action row / inter-message gap.
    height += if entry.message.role == MessageRole::User {
        66.0 * scale
    } else {
        76.0 * scale
    };
    if sig.reasoning_expanded
        && let Some(ref r) = entry.message.reasoning
    {
        let r_lines = ((r.chars().count() as f32) / chars_per_line)
            .ceil()
            .max(1.0);
        height += r_lines * (18.0 * scale) + 46.0 * scale;
    }
    if sig.editing {
        height += 96.0 * scale;
    }
    if sig.is_error {
        height += 72.0 * scale;
    }
    height.max(MIN_ROW_HEIGHT)
}
