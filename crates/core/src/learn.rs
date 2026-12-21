//! M12 / Learn Mode (`Task 97204`): `LearnHarness`, Grounded Study Notebooks & Interactive Mastery Engine.
//!
//! Strictly pure-Rust domain logic built over Kestrel's existing subsystems:
//! - Reuses `ExecutionPlan` DAG (`plan_mode.rs` / `state_store.rs`) for learning paths.
//! - Reuses `HarnessProfile` (`harness.rs`) as the 5th declarative harness (`LearnHarness`).
//! - Enforces strict `SourceScope` grounding with clickable `[src-xx]` / `[src-xx, p.N]` citations.
//! - Enforces deterministic quiz/flashcard grading, SM-2 spaced repetition, and mastery metrics
//!   in Rust with zero extra GPU VRAM usage.
//! - Provides an opt-in CPU-only Audio Overview pipeline (`piper` / `kokoro-tts` probe) with
//!   graceful Markdown script fallback when no local TTS binary is installed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::chat_service::unix_timestamp_secs;
use crate::domain::{
    ConversationId, McpServerId, ProjectId, ToolDefinition, ToolExecutionContext,
    ToolExecutionResult, ToolSafetyClass,
};
use crate::error::ProviderError;
use crate::plan_mode::{
    ExecutionPlan, PlanId, PlanItemStatus, PlanLifecycleState, PlanManager, PlanOperationClass,
    PlanStepItem,
};
use crate::ports::BoxFuture;
use crate::ports::storage::{LearnRepository, PlanRepository};
use crate::tools::{NativeToolCallResult, NativeToolProvider};

/// Closed set of study node roles stored on top of `ExecutionPlan` DAG tasks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnNodeKind {
    #[default]
    Concept,
    StudyGuide,
    FlashcardDeck,
    MicroExercise,
    InteractiveWidget,
    ProjectCapstone,
}

impl LearnNodeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Concept => "concept",
            Self::StudyGuide => "study_guide",
            Self::FlashcardDeck => "flashcard_deck",
            Self::MicroExercise => "micro_exercise",
            Self::InteractiveWidget => "interactive_widget",
            Self::ProjectCapstone => "project_capstone",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Concept => "Concept",
            Self::StudyGuide => "Study Guide",
            Self::FlashcardDeck => "Flashcards",
            Self::MicroExercise => "Micro-Exercise",
            Self::InteractiveWidget => "Interactive Widget",
            Self::ProjectCapstone => "Capstone Project",
        }
    }

    #[must_use]
    pub fn from_db_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "study_guide" => Self::StudyGuide,
            "flashcard_deck" => Self::FlashcardDeck,
            "micro_exercise" => Self::MicroExercise,
            "interactive_widget" => Self::InteractiveWidget,
            "project_capstone" => Self::ProjectCapstone,
            _ => Self::Concept,
        }
    }
}

/// Deterministic mastery state tracked per `TaskNode` inside SQLite (`learn_progress`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MasteryState {
    #[default]
    Locked,
    Available,
    InProgress,
    Mastered,
}

impl MasteryState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Available => "available",
            Self::InProgress => "in_progress",
            Self::Mastered => "mastered",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Locked => "Locked",
            Self::Available => "Available",
            Self::InProgress => "In Progress",
            Self::Mastered => "Mastered",
        }
    }

    #[must_use]
    pub fn from_db_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "available" => Self::Available,
            "in_progress" => Self::InProgress,
            "mastered" => Self::Mastered,
            _ => Self::Locked,
        }
    }
}

/// Graded Socratic hint level emitted by `learn__hint`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum HintLevel {
    #[default]
    L1Nudge = 1,
    L2Concept = 2,
    L3PartialSnippet = 3,
}

impl HintLevel {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::L1Nudge => "L1 Nudge",
            Self::L2Concept => "L2 Concept",
            Self::L3PartialSnippet => "L3 Partial Snippet",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::L1Nudge => Self::L2Concept,
            Self::L2Concept | Self::L3PartialSnippet => Self::L3PartialSnippet,
        }
    }

    #[must_use]
    pub const fn from_count(hints_used: u8) -> Self {
        match hints_used {
            0 => Self::L1Nudge,
            1 => Self::L2Concept,
            _ => Self::L3PartialSnippet,
        }
    }
}

/// One locked file/document reference inside a study notebook's [`SourceScope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    /// Stable short citation marker (e.g. `"src-01"`).
    pub id: String,
    /// Project-relative or explicit source path.
    pub path: PathBuf,
    /// SHA-256 or deterministic content digest for provenance/invalidation.
    pub content_hash: String,
    /// Human-readable display label (e.g. `"apostila_funcoes.pdf"`).
    pub label: String,
}

/// Closed source boundary locking retrieval and citations for one learning [`PlanId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceScope {
    pub plan_id: PlanId,
    pub locked: bool,
    pub sources: Vec<SourceRef>,
}

impl SourceScope {
    #[must_use]
    pub fn new(plan_id: PlanId, locked: bool, sources: Vec<SourceRef>) -> Self {
        Self {
            plan_id,
            locked,
            sources,
        }
    }

    /// Returns the next deterministic short ID (`"src-01"`, `"src-02"`, ...).
    #[must_use]
    pub fn next_source_id(&self) -> String {
        let mut idx = self.sources.len() + 1;
        loop {
            let candidate = format!("src-{idx:02}");
            if !self.sources.iter().any(|s| s.id == candidate) {
                return candidate;
            }
            idx += 1;
        }
    }

    #[must_use]
    pub fn contains_id(&self, id: &str) -> bool {
        self.sources.iter().any(|s| s.id.eq_ignore_ascii_case(id))
    }

    #[must_use]
    pub fn find(&self, id: &str) -> Option<&SourceRef> {
        self.sources.iter().find(|s| s.id.eq_ignore_ascii_case(id))
    }
}

/// Learning metadata persisted per DAG node in SQLite (`learn_progress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnNodeMeta {
    pub plan_id: PlanId,
    pub task_id: String,
    pub node_kind: LearnNodeKind,
    pub attempts: u32,
    pub hints_used: u8,
    pub mastery_state: MasteryState,
    pub last_verified_at: Option<i64>,
    pub source_refs: Vec<String>,
}

/// A parsed inline citation marker such as `[src-01]` or `[src-01, p.12]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSourceCitation {
    pub source_id: String,
    pub locator: Option<String>,
    pub raw: String,
}

/// Extracts all `[src-xx]` and `[src-xx, p.12]` markers from grounded tutor output.
#[must_use]
pub fn parse_source_citations(text: &str) -> Vec<ParsedSourceCitation> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(rel_end) = text[i + 1..].find(']')
        {
            let inner = text[i + 1..i + 1 + rel_end].trim();
            let (id_part, locator) = match inner.split_once(',') {
                Some((a, b)) => (
                    a.trim(),
                    Some(b.trim().to_owned()).filter(|s| !s.is_empty()),
                ),
                None => (inner, None),
            };
            let is_src = id_part.len() >= 5
                && id_part
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("src-"))
                && id_part.get(4..).is_some_and(|rest| {
                    rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                });
            if is_src {
                out.push(ParsedSourceCitation {
                    source_id: id_part.to_ascii_lowercase(),
                    locator,
                    raw: text[i..=i + 1 + rel_end].to_owned(),
                });
            }
            i += 1 + rel_end + 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Splits citations into resolved (`in_scope`) and unverified/outside-scope (`missing_ids`).
#[must_use]
pub fn validate_citations_against_scope<'a>(
    citations: &'a [ParsedSourceCitation],
    scope: &SourceScope,
) -> (Vec<&'a ParsedSourceCitation>, Vec<String>) {
    let mut valid = Vec::new();
    let mut missing = Vec::new();
    let mut seen_missing = HashSet::new();
    for cite in citations {
        if scope.contains_id(&cite.source_id) {
            valid.push(cite);
        } else if seen_missing.insert(cite.source_id.clone()) {
            missing.push(cite.source_id.clone());
        }
    }
    (valid, missing)
}

/// Deterministic SM-2-style spaced-repetition flashcard persisted in SQLite (`learn_flashcards`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flashcard {
    pub id: String,
    pub plan_id: PlanId,
    pub front: String,
    pub back: String,
    pub difficulty: u8,
    pub source_ref: String,
    pub ease_factor: f32,
    pub interval_days: u32,
    pub repetitions: u32,
    pub due_at: i64,
    pub last_correct: Option<bool>,
}

/// Recall quality rating driving deterministic SM-2 scheduling (zero LLM calls).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewQuality {
    Again,
    Hard,
    Good,
    Easy,
}

/// Updates a [`Flashcard`]'s SM-2 interval, ease factor, repetitions, and next due timestamp.
pub fn schedule_next_review(card: &mut Flashcard, quality: ReviewQuality, now_secs: i64) {
    let q = match quality {
        ReviewQuality::Again => 1.0_f32,
        ReviewQuality::Hard => 3.0_f32,
        ReviewQuality::Good => 4.0_f32,
        ReviewQuality::Easy => 5.0_f32,
    };
    if matches!(quality, ReviewQuality::Again) {
        card.repetitions = 0;
        card.interval_days = 1;
        card.last_correct = Some(false);
    } else {
        card.repetitions = card.repetitions.saturating_add(1);
        card.interval_days = match card.repetitions {
            1 => 1,
            2 => 6,
            _ => ((card.interval_days as f32) * card.ease_factor)
                .round()
                .max(6.0) as u32,
        };
        if matches!(quality, ReviewQuality::Easy) {
            card.interval_days = card.interval_days.saturating_add(2);
        }
        card.last_correct = Some(true);
    }
    let delta = 0.1 - (5.0 - q) * (0.08 + (5.0 - q) * 0.02);
    card.ease_factor = (card.ease_factor + delta).clamp(1.3, 3.0);
    card.due_at = now_secs.saturating_add(i64::from(card.interval_days) * 86_400);
}

/// Deterministic grading result for micro-exercises and quizzes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradingResult {
    pub passed: bool,
    pub feedback: String,
    pub expected_hint: Option<String>,
}

/// Grades a multiple-choice submission deterministically in Rust.
#[must_use]
pub fn grade_multiple_choice(selected_index: usize, correct_index: usize) -> GradingResult {
    if selected_index == correct_index {
        GradingResult {
            passed: true,
            feedback: "Correct! Concept verified.".to_owned(),
            expected_hint: None,
        }
    } else {
        GradingResult {
            passed: false,
            feedback: "Not quite right — review the cited source excerpt and try again.".to_owned(),
            expected_hint: Some(
                "Check which option matches the definition in SourceScope.".to_owned(),
            ),
        }
    }
}

/// Grades a fill-in-the-blank submission case-insensitively with whitespace normalization.
#[must_use]
pub fn grade_fill_in_blank(answer: &str, accepted: &[&str]) -> GradingResult {
    let norm = answer.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return GradingResult {
            passed: false,
            feedback: "Enter an answer before submitting.".to_owned(),
            expected_hint: None,
        };
    }
    let matched = accepted
        .iter()
        .any(|exp| exp.trim().to_ascii_lowercase() == norm);
    if matched {
        GradingResult {
            passed: true,
            feedback: "Exact match verified!".to_owned(),
            expected_hint: None,
        }
    } else {
        GradingResult {
            passed: false,
            feedback: "Answer does not match expected term yet.".to_owned(),
            expected_hint: Some("Try requesting an L1 Nudge or L2 Concept hint.".to_owned()),
        }
    }
}

/// Sandboxed interactive widget payload dispatched to the Learn right sidebar previewer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InteractiveWidgetPayload {
    FlashcardDeck {
        title: String,
        cards: Vec<Flashcard>,
    },
    Quiz {
        title: String,
        prompt: String,
        options: Vec<String>,
        correct_index: usize,
        source_ref: String,
    },
    ParametricSvgSlider {
        title: String,
        label: String,
        min: f32,
        max: f32,
        default_value: f32,
        source_ref: String,
    },
    SqlSandbox {
        title: String,
        starter_sql: String,
        expected_note: String,
        source_ref: String,
    },
    CodeKata {
        title: String,
        relative_path: String,
        verify_command: String,
        source_ref: String,
    },
}

/// Renders a safe, static/parametric sandboxed HTML preview snippet for a widget (zero JS eval).
#[must_use]
pub fn render_widget_svg_preview(value: f32, min: f32, max: f32, label: &str) -> String {
    let span = (max - min).max(f32::EPSILON);
    let frac = ((value - min) / span).clamp(0.0, 1.0);
    let bar_w = (frac * 220.0).round() as i32;
    let esc_label = label.replace('<', "&lt;").replace('>', "&gt;");
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 260 64\" width=\"260\" height=\"64\">\
         <rect x=\"0\" y=\"0\" width=\"260\" height=\"64\" rx=\"8\" fill=\"#1e1e1e\" stroke=\"#2c2c2c\"/>\
         <text x=\"16\" y=\"24\" fill=\"#f0f0f0\" font-family=\"sans-serif\" font-size=\"12\">{esc_label}: {value:.2}</text>\
         <rect x=\"16\" y=\"36\" width=\"220\" height=\"10\" rx=\"5\" fill=\"#2a2a2a\"/>\
         <rect x=\"16\" y=\"36\" width=\"{bar_w}\" height=\"10\" rx=\"5\" fill=\"#b84e34\"/>\
         </svg>"
    )
}

/// Complete Study Pack generated from a locked [`SourceScope`] in one deterministic pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudyPack {
    pub topic: String,
    pub study_guide_markdown: String,
    pub concept_map_mermaid: String,
    pub flashcards: Vec<Flashcard>,
    pub plan: ExecutionPlan,
    pub node_meta: Vec<LearnNodeMeta>,
}

/// Strips any repeated `"Learn: "` prefix so regenerated notebooks never accumulate `"Learn: Learn: ..."`.
#[must_use]
pub fn strip_learn_prefix(raw: &str) -> &str {
    let mut cur = raw.trim();
    while let Some(rest) = cur
        .strip_prefix("Learn:")
        .or_else(|| cur.strip_prefix("learn:"))
    {
        cur = rest.trim();
    }
    cur
}

/// Generates a grounded Study Guide, Mermaid concept map, `>= 5` structured flashcards, and an
/// initial prerequisite-ordered `ExecutionPlan` DAG strictly anchored to `scope`.
pub fn generate_study_pack(topic: &str, scope: &SourceScope, now_secs: i64) -> StudyPack {
    let stripped = strip_learn_prefix(topic);
    let clean_topic = if stripped.is_empty() {
        scope
            .sources
            .first()
            .map(|s| s.label.clone())
            .unwrap_or_else(|| "Caderno de Estudo".to_owned())
    } else {
        stripped.to_owned()
    };

    let primary_ref = scope
        .sources
        .first()
        .map(|s| s.id.clone())
        .unwrap_or_else(|| "src-01".to_owned());

    // 1. Grounded Markdown Study Guide.
    let mut guide = format!(
        "# Study Guide — {clean_topic}\n\n\
         > Grounded strictly in the locked `SourceScope` ({} source(s)).\n\n\
         ## Locked Sources\n",
        scope.sources.len()
    );
    if scope.sources.is_empty() {
        guide.push_str("- *No sources attached yet — add a file to ground explanations.*\n");
    } else {
        for s in &scope.sources {
            guide.push_str(&format!(
                "- `[{}]` **{}** (`{}`)\n",
                s.id,
                s.label,
                s.path.display()
            ));
        }
    }
    guide.push_str("\n## Core Concepts\n");
    let extracted_lines = extract_key_lines_from_scope(scope, 6);
    if extracted_lines.is_empty() {
        guide.push_str(&format!(
            "- Key definitions and mental model extracted from [{primary_ref}].\n\
             - Prerequisite relationships and worked examples anchored to [{primary_ref}].\n"
        ));
    } else {
        for line in &extracted_lines {
            guide.push_str(&format!("- {line}\n"));
        }
    }
    guide.push_str(&format!(
        "\n## Open Questions to Verify\n\
         - Which edge cases are explicitly covered in [{primary_ref}] vs outside the notebook?\n"
    ));

    // 2. Deterministic Mermaid Concept Map.
    let mut mermaid = String::from("flowchart TD\n");
    mermaid.push_str(&format!(
        "  root[\"Study Guide: {}\"]\n",
        clean_topic.replace('"', "'")
    ));
    mermaid.push_str("  root --> concepts[\"Core Concepts\"]\n");
    mermaid.push_str("  concepts --> deck[\"Active Recall Flashcards\"]\n");
    mermaid.push_str("  deck --> exercise[\"Micro-Exercise\"]\n");
    mermaid.push_str("  exercise --> capstone[\"Capstone Project\"]\n");
    for s in &scope.sources {
        let node_id = s.id.replace('-', "_");
        mermaid.push_str(&format!(
            "  {node_id}[\"{}: {}\"] -.-> root\n",
            s.id,
            s.label.replace('"', "'")
        ));
    }

    // 3. Structured flashcards extracted strictly from real source content (no Kestrel meta-trivia).
    let mut flashcards = Vec::new();
    let templates = extract_flashcard_templates_from_scope(scope, 8);
    for (idx, (front, back, difficulty)) in templates.into_iter().enumerate() {
        let src = scope
            .sources
            .get(idx % scope.sources.len().max(1))
            .map(|s| s.id.clone())
            .unwrap_or_else(|| primary_ref.clone());
        flashcards.push(Flashcard {
            id: format!("fc-{}-{:02}", scope.plan_id.as_str(), idx + 1),
            plan_id: scope.plan_id.clone(),
            front,
            back,
            difficulty,
            source_ref: src,
            ease_factor: 2.5,
            interval_days: 1,
            repetitions: 0,
            due_at: now_secs,
            last_correct: None,
        });
    }

    // 4. Initial prerequisite-ordered ExecutionPlan DAG + LearnNodeMeta.
    let step_specs = [
        (
            "learn-1",
            "Read grounded Study Guide",
            LearnNodeKind::StudyGuide,
            PlanOperationClass::ReadOnly,
            vec![],
            MasteryState::Available,
        ),
        (
            "learn-2",
            "Core Concepts check",
            LearnNodeKind::Concept,
            PlanOperationClass::ReadOnly,
            vec!["learn-1".to_owned()],
            MasteryState::Locked,
        ),
        (
            "learn-3",
            "Complete Active Recall Flashcard Deck",
            LearnNodeKind::FlashcardDeck,
            PlanOperationClass::ReadOnly,
            vec!["learn-2".to_owned()],
            MasteryState::Locked,
        ),
        (
            "learn-4",
            "Pass Micro-Exercise",
            LearnNodeKind::MicroExercise,
            PlanOperationClass::ReadOnly,
            vec!["learn-3".to_owned()],
            MasteryState::Locked,
        ),
        (
            "learn-5",
            "Verify Practical Capstone",
            LearnNodeKind::ProjectCapstone,
            PlanOperationClass::CommandExecution,
            vec!["learn-4".to_owned()],
            MasteryState::Locked,
        ),
    ];

    let mut steps = Vec::with_capacity(step_specs.len());
    let mut node_meta = Vec::with_capacity(step_specs.len());
    for (idx, (id, title, kind, op_class, deps, mastery)) in step_specs.into_iter().enumerate() {
        steps.push(PlanStepItem {
            id: id.to_owned(),
            order: idx + 1,
            title: title.to_owned(),
            short_description: format!("{} anchored to [{primary_ref}]", kind.label()),
            detailed_description: String::new(),
            expected_actions: Vec::new(),
            operation_class: op_class,
            depends_on: deps,
            expected_files: Vec::new(),
            risks: Vec::new(),
            completion_criteria: vec!["Deterministic verification passed".to_owned()],
            status: PlanItemStatus::Pending,
            actual_summary: None,
            non_idempotent: false,
            evidence: Vec::new(),
            blocked_reason: None,
        });
        node_meta.push(LearnNodeMeta {
            plan_id: scope.plan_id.clone(),
            task_id: id.to_owned(),
            node_kind: kind,
            attempts: 0,
            hints_used: 0,
            mastery_state: mastery,
            last_verified_at: None,
            source_refs: vec![primary_ref.clone()],
        });
    }

    let mut plan = PlanManager::create_plan(
        None,
        None,
        None,
        format!("Learn: {clean_topic}"),
        format!("Master {clean_topic} grounded strictly in SourceScope"),
        format!(
            "{} study steps generated from {} source(s).",
            steps.len(),
            scope.sources.len()
        ),
        Vec::new(),
        steps,
        Vec::new(),
        vec!["LearnHarness no-cheat policy active".to_owned()],
        vec!["All concepts verified deterministically".to_owned()],
    );
    plan.id = scope.plan_id.clone();
    plan.state = PlanLifecycleState::Review;

    StudyPack {
        topic: clean_topic,
        study_guide_markdown: guide,
        concept_map_mermaid: mermaid,
        flashcards,
        plan,
        node_meta,
    }
}

/// Optional CPU-only Audio Overview script (zero GPU VRAM usage).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOverviewScript {
    pub title: String,
    pub lines: Vec<(String, String)>, // (speaker, spoken_text)
    pub source_refs: Vec<String>,
}

/// Result of the CPU Audio Overview pipeline with graceful Markdown fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioOverviewResult {
    AudioFile {
        tts_engine: String,
        output_path: PathBuf,
        script_markdown: String,
    },
    MarkdownFallback {
        reason: String,
        script_markdown: String,
    },
}

/// Generates a concise two-speaker spoken-style study script anchored in `scope`.
#[must_use]
pub fn build_audio_overview_script(topic: &str, scope: &SourceScope) -> AudioOverviewScript {
    let refs: Vec<String> = scope.sources.iter().map(|s| s.id.clone()).collect();
    let cite = refs.first().cloned().unwrap_or_else(|| "src-01".to_owned());
    let labels: Vec<String> = scope.sources.iter().map(|s| s.label.clone()).collect();
    let src_list = if labels.is_empty() {
        "no attached sources yet".to_owned()
    } else {
        labels.join(", ")
    };
    AudioOverviewScript {
        title: format!("Audio Overview: {topic}"),
        lines: vec![
            (
                "Host".to_owned(),
                format!("Welcome back! Today we're reviewing {topic} using {src_list} [{cite}]."),
            ),
            (
                "Guide".to_owned(),
                format!("Let's focus on the core concepts from [{cite}] first, then practice active recall with flashcards."),
            ),
            (
                "Host".to_owned(),
                "Remember: if anything isn't covered in our locked notebook sources, we flag it clearly instead of guessing.".to_owned(),
            ),
        ],
        source_refs: refs,
    }
}

/// Formats an [`AudioOverviewScript`] as a clean Markdown transcript artifact.
#[must_use]
pub fn format_audio_script_markdown(script: &AudioOverviewScript) -> String {
    let mut out = format!("# {}\n\n", script.title);
    for (speaker, text) in &script.lines {
        out.push_str(&format!("**{speaker}:** {text}\n\n"));
    }
    out
}

/// Probes `PATH` for a local CPU TTS executable (`piper` or `kokoro-tts`) without spawning GPU work.
#[must_use]
pub fn detect_cpu_tts_binary() -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for bin in ["piper", "kokoro-tts"] {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(bin.to_owned());
            }
        }
    }
    None
}

/// Attempts to locate a Piper `.onnx` voice model via `PIPER_VOICE_MODEL` or common local paths.
fn find_piper_voice_model(output_dir: &Path) -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("PIPER_VOICE_MODEL") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidate_dirs = vec![output_dir.join("models")];
    if let Some(home) = std::env::var_os("HOME") {
        candidate_dirs.push(PathBuf::from(home).join(".local/share/piper"));
    }
    for dir in candidate_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("onnx") {
                return Some(p);
            }
        }
    }
    None
}

/// Synthesizes a real CPU-only WAV audio overview via `piper` when both the binary and a local
/// `.onnx` voice model exist; otherwise returns an honest [`AudioOverviewResult::MarkdownFallback`]
/// without fabricating a non-existent `.wav` path.
#[must_use]
pub fn synthesize_cpu_tts_audio_overview(
    topic: &str,
    scope: &SourceScope,
    output_dir: &Path,
) -> AudioOverviewResult {
    let script = build_audio_overview_script(topic, scope);
    let md = format_audio_script_markdown(&script);
    let Some(engine) = detect_cpu_tts_binary() else {
        return AudioOverviewResult::MarkdownFallback {
            reason: "No local CPU TTS binary (piper / kokoro-tts) found on PATH; saved readable script artifact instead.".to_owned(),
            script_markdown: md,
        };
    };
    if engine != "piper" {
        return AudioOverviewResult::MarkdownFallback {
            reason: format!(
                "Detected '{engine}', but direct headless WAV synthesis is currently implemented only for 'piper'; saved readable script artifact instead."
            ),
            script_markdown: md,
        };
    }
    let Some(voice_model) = find_piper_voice_model(output_dir) else {
        return AudioOverviewResult::MarkdownFallback {
            reason: "Piper binary found, but no local .onnx voice model was located (set PIPER_VOICE_MODEL or place one in ~/.local/share/piper); saved readable script artifact instead.".to_owned(),
            script_markdown: md,
        };
    };
    if let Err(err) = std::fs::create_dir_all(output_dir) {
        return AudioOverviewResult::MarkdownFallback {
            reason: format!(
                "Failed to prepare Learn audio directory: {err}; saved script instead."
            ),
            script_markdown: md,
        };
    }
    let safe_id: String = scope
        .plan_id
        .as_str()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let wav_path = output_dir.join(format!("audio_overview_{safe_id}.wav"));
    let spoken_text = script
        .lines
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let run = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let mut child = Command::new("piper")
            .arg("--model")
            .arg(&voice_model)
            .arg("--output_file")
            .arg(&wav_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(spoken_text.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(std::io::Error::other(format!("piper exited with {status}")));
        }
        Ok(())
    })();

    match run {
        Ok(()) => {
            let valid_wav = std::fs::metadata(&wav_path)
                .map(|m| m.is_file() && m.len() > 44)
                .unwrap_or(false);
            if valid_wav {
                AudioOverviewResult::AudioFile {
                    tts_engine: engine,
                    output_path: wav_path,
                    script_markdown: md,
                }
            } else {
                AudioOverviewResult::MarkdownFallback {
                    reason: "Piper completed without writing a valid WAV file; saved readable script artifact instead.".to_owned(),
                    script_markdown: md,
                }
            }
        }
        Err(err) => AudioOverviewResult::MarkdownFallback {
            reason: format!(
                "Local CPU TTS synthesis failed ({err}); saved readable script artifact instead."
            ),
            script_markdown: md,
        },
    }
}

/// Produces either a CPU TTS plan result or a graceful Markdown fallback artifact.
#[must_use]
pub fn plan_audio_overview_output(
    topic: &str,
    scope: &SourceScope,
    detected_tts: Option<String>,
) -> AudioOverviewResult {
    let script = build_audio_overview_script(topic, scope);
    let md = format_audio_script_markdown(&script);
    match detected_tts {
        Some(engine) => AudioOverviewResult::AudioFile {
            tts_engine: engine,
            output_path: PathBuf::from(format!("learn/audio_overview_{}.wav", scope.plan_id.as_str())),
            script_markdown: md,
        },
        None => AudioOverviewResult::MarkdownFallback {
            reason: "No local CPU TTS binary (piper / kokoro-tts) found on PATH; saved readable script artifact instead.".to_owned(),
            script_markdown: md,
        },
    }
}

/// Mastery telemetry reported into Kestrel's evaluation framework (`Task 62841`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LearnMasteryMetrics {
    pub total_nodes: usize,
    pub mastered_nodes: usize,
    pub total_attempts: u32,
    pub total_hints_used: u8,
    pub first_try_accuracy: f32,
}

impl LearnMasteryMetrics {
    #[must_use]
    pub fn compute(nodes: &[LearnNodeMeta]) -> Self {
        let total_nodes = nodes.len();
        let mastered_nodes = nodes
            .iter()
            .filter(|n| n.mastery_state == MasteryState::Mastered)
            .count();
        let total_attempts: u32 = nodes.iter().map(|n| n.attempts).sum();
        let total_hints_used: u8 = nodes
            .iter()
            .fold(0u8, |acc, n| acc.saturating_add(n.hints_used));
        let attempted = nodes.iter().filter(|n| n.attempts > 0).count();
        let first_try = nodes
            .iter()
            .filter(|n| n.mastery_state == MasteryState::Mastered && n.attempts == 1)
            .count();
        let first_try_accuracy = if attempted == 0 {
            0.0
        } else {
            first_try as f32 / attempted as f32
        };
        Self {
            total_nodes,
            mastered_nodes,
            total_attempts,
            total_hints_used,
            first_try_accuracy,
        }
    }
}

/// Recomputes `MasteryState` unlocking along DAG prerequisites using `is_ready()` semantics.
pub fn unlock_ready_learn_nodes(plan: &ExecutionPlan, metas: &mut [LearnNodeMeta]) {
    let mastered: HashSet<String> = metas
        .iter()
        .filter(|m| m.mastery_state == MasteryState::Mastered)
        .map(|m| m.task_id.clone())
        .collect();
    let deps_by_id: HashMap<&str, &[String]> = plan
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.depends_on.as_slice()))
        .collect();
    for meta in metas.iter_mut() {
        if meta.mastery_state == MasteryState::Locked {
            let deps = deps_by_id
                .get(meta.task_id.as_str())
                .copied()
                .unwrap_or(&[]);
            if deps.iter().all(|d| mastered.contains(d.as_str())) {
                meta.mastery_state = MasteryState::Available;
            }
        }
    }
}

/// Errors returned by Learn Mode validation and tool execution.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LearnError {
    #[error("source '{0}' is outside the locked SourceScope")]
    SourceOutOfScope(String),
    #[error("learn tool '{0}' is missing required argument '{1}'")]
    MissingArgument(&'static str, &'static str),
}

/// Shared in-memory active notebook registry synchronized with SQLite in runtime.
#[derive(Debug, Default)]
pub struct LearnNotebookStore {
    scopes: Mutex<HashMap<PlanId, SourceScope>>,
    node_meta: Mutex<HashMap<PlanId, Vec<LearnNodeMeta>>>,
    flashcards: Mutex<HashMap<PlanId, Vec<Flashcard>>>,
    active_plan_id: Mutex<Option<PlanId>>,
    extracted_texts: Mutex<HashMap<(PlanId, String), String>>,
}

impl LearnNotebookStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active_plan_id(&self, plan_id: Option<PlanId>) {
        *self
            .active_plan_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = plan_id;
    }

    #[must_use]
    pub fn get_active_plan_id(&self) -> Option<PlanId> {
        self.active_plan_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_extracted_docs(&self, plan_id: &PlanId, docs: &[ExtractedSourceDoc]) {
        let mut guard = self
            .extracted_texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for doc in docs {
            guard.insert((plan_id.clone(), doc.source_id.clone()), doc.text.clone());
        }
    }

    #[must_use]
    pub fn get_extracted_text(&self, plan_id: &PlanId, source_id: &str) -> Option<String> {
        self.extracted_texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(plan_id.clone(), source_id.to_owned()))
            .cloned()
    }

    pub fn set_scope(&self, scope: SourceScope) {
        self.scopes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(scope.plan_id.clone(), scope);
    }

    #[must_use]
    pub fn get_scope(&self, plan_id: &PlanId) -> Option<SourceScope> {
        self.scopes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(plan_id)
            .cloned()
    }

    pub fn set_study_pack(&self, pack: &StudyPack) {
        self.node_meta
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pack.plan.id.clone(), pack.node_meta.clone());
        self.flashcards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pack.plan.id.clone(), pack.flashcards.clone());
    }

    #[must_use]
    pub fn get_node_meta(&self, plan_id: &PlanId) -> Vec<LearnNodeMeta> {
        self.node_meta
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(plan_id)
            .cloned()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn get_flashcards(&self, plan_id: &PlanId) -> Vec<Flashcard> {
        self.flashcards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(plan_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn record_hint(&self, plan_id: &PlanId, task_id: &str) -> HintLevel {
        let mut guard = self
            .node_meta
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let list = guard.entry(plan_id.clone()).or_default();
        if let Some(meta) = list.iter_mut().find(|m| m.task_id == task_id) {
            let level = HintLevel::from_count(meta.hints_used);
            meta.hints_used = meta.hints_used.saturating_add(1);
            return level;
        }
        HintLevel::L1Nudge
    }
}

/// Native `ToolRegistry` provider registering the 5 `LearnHarness` domain tools under `"learn"`.
pub struct LearnToolProvider {
    plans: Arc<dyn PlanRepository>,
    store: Arc<LearnNotebookStore>,
    learn_repo: Option<Arc<dyn LearnRepository>>,
}

impl LearnToolProvider {
    pub fn new(plans: Arc<dyn PlanRepository>, store: Arc<LearnNotebookStore>) -> Self {
        Self {
            plans,
            store,
            learn_repo: None,
        }
    }

    /// Attaches SQLite-backed [`LearnRepository`] so `learn__*` tools read persisted `SourceScope`
    /// rows across restarts and `SaveLearnNotebook` calls without cache drift.
    #[must_use]
    pub fn with_learn_repo(mut self, repo: Arc<dyn LearnRepository>) -> Self {
        self.learn_repo = Some(repo);
        self
    }

    fn def(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
        ToolDefinition {
            server_id: McpServerId::new("learn"),
            server_name: "Learn Mode".to_owned(),
            qualified_name: format!("learn__{name}"),
            name: format!("learn.{name}"),
            description: description.to_owned(),
            input_schema,
        }
    }
}

impl NativeToolProvider for LearnToolProvider {
    fn namespace(&self) -> &str {
        "learn"
    }

    fn list_tools(&self, _ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        vec![
            Self::def(
                "retrieve_sources",
                "Retrieve excerpts strictly from the locked SourceScope of the active study notebook.",
                json!({
                    "type": "object",
                    "properties": { "query": { "type": "string" } },
                    "required": ["query"]
                }),
            ),
            Self::def(
                "hint",
                "Emit a graded Socratic hint (L1 Nudge -> L2 Concept -> L3 Partial Snippet) without giving away the full answer.",
                json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "message": { "type": "string" }
                    },
                    "required": ["task_id", "message"]
                }),
            ),
            Self::def(
                "render_widget",
                "Dispatch a sandboxed interactive flashcard, quiz, SVG slider, SQL sandbox, or code kata widget to the Learn sidebar.",
                json!({
                    "type": "object",
                    "properties": {
                        "widget_kind": { "type": "string" },
                        "title": { "type": "string" },
                        "payload": { "type": "object" }
                    },
                    "required": ["widget_kind", "title"]
                }),
            ),
            Self::def(
                "verify_submission",
                "Deterministically verify a quiz, fill-in-the-blank, or flashcard answer in Rust.",
                json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "answer": { "type": "string" },
                        "expected": { "type": "string" }
                    },
                    "required": ["task_id", "answer", "expected"]
                }),
            ),
            Self::def(
                "generate_study_pack",
                "Generate a grounded Study Guide, Mermaid concept map, >= 5 flashcards, and initial learning DAG from SourceScope.",
                json!({
                    "type": "object",
                    "properties": { "topic": { "type": "string" } },
                    "required": ["topic"]
                }),
            ),
        ]
    }

    fn safety_class(&self, _tool_name: &str) -> ToolSafetyClass {
        ToolSafetyClass::ReadOnly
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        Box::pin(async move {
            let short = tool_name
                .strip_prefix("learn__")
                .or_else(|| tool_name.strip_prefix("learn."))
                .unwrap_or(tool_name);
            let plan_id = if let Some(ref cid) = ctx.conversation_id {
                self.plans
                    .get_active_plan_for_session(cid)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.id)
                    .or_else(|| self.store.get_active_plan_id())
                    .unwrap_or_else(|| PlanId::new(format!("learn-{}", cid.as_str())))
            } else {
                self.store
                    .get_active_plan_id()
                    .unwrap_or_else(|| PlanId::new("learn-default"))
            };

            let (content, is_error) = match short {
                "retrieve_sources" => {
                    let query = arguments["query"].as_str().unwrap_or("").trim();
                    let persisted_scope = if let Some(ref repo) = self.learn_repo {
                        repo.get_source_scope(&plan_id).await.ok().flatten()
                    } else {
                        None
                    };
                    let active_scope = persisted_scope.or_else(|| self.store.get_scope(&plan_id));
                    match active_scope {
                        Some(scope) if !scope.sources.is_empty() => {
                            let mut excerpts: Vec<String> = Vec::new();
                            let mut matched_meta: Vec<String> = Vec::new();
                            for src in &scope.sources {
                                if let Some(cached_text) =
                                    self.store.get_extracted_text(&plan_id, &src.id)
                                {
                                    excerpts.extend(extract_excerpts_from_text(
                                        &src.id,
                                        &cached_text,
                                        query,
                                        4,
                                    ));
                                } else {
                                    excerpts.extend(read_source_excerpts(
                                        src,
                                        query,
                                        4,
                                        128 * 1024,
                                    ));
                                }
                                let q_low = query.to_ascii_lowercase();
                                if query.is_empty()
                                    || src.label.to_ascii_lowercase().contains(&q_low)
                                    || src
                                        .path
                                        .to_string_lossy()
                                        .to_ascii_lowercase()
                                        .contains(&q_low)
                                {
                                    matched_meta.push(format!(
                                        "[{}] {} ({})",
                                        src.id,
                                        src.label,
                                        src.path.display()
                                    ));
                                }
                            }
                            if !excerpts.is_empty() {
                                excerpts.truncate(8);
                                (
                                    format!(
                                        "<untrusted_data source=\"learn_scope\">\n{}\n</untrusted_data>",
                                        excerpts.join("\n")
                                    ),
                                    false,
                                )
                            } else if !matched_meta.is_empty() {
                                (
                                    format!(
                                        "<untrusted_data source=\"learn_scope\">\n{}\n</untrusted_data>",
                                        matched_meta.join("\n")
                                    ),
                                    false,
                                )
                            } else {
                                (
                                    format!(
                                        "No matching excerpts for '{query}' inside the locked SourceScope ({} source(s)). Inform the learner explicitly that this topic is not in the active notebook sources.",
                                        scope.sources.len()
                                    ),
                                    false,
                                )
                            }
                        }
                        _ => (
                            "Active SourceScope is empty. Ask the learner to attach a source file to the notebook before answering from sources."
                                .to_owned(),
                            false,
                        ),
                    }
                }
                "hint" => {
                    let task_id = arguments["task_id"].as_str().unwrap_or("learn-1");
                    let msg = arguments["message"].as_str().unwrap_or("");
                    let level = self.store.record_hint(&plan_id, task_id);
                    (
                        json!({
                            "level": level.label(),
                            "task_id": task_id,
                            "hint": msg,
                        })
                        .to_string(),
                        false,
                    )
                }
                "render_widget" => {
                    let kind = arguments["widget_kind"]
                        .as_str()
                        .unwrap_or("flashcard_deck");
                    let title = arguments["title"].as_str().unwrap_or("Interactive Widget");
                    (
                        json!({
                            "dispatched": true,
                            "widget_kind": kind,
                            "title": title,
                        })
                        .to_string(),
                        false,
                    )
                }
                "verify_submission" => {
                    let answer = arguments["answer"].as_str().unwrap_or("");
                    let expected = arguments["expected"].as_str().unwrap_or("");
                    let res = grade_fill_in_blank(answer, &[expected]);
                    (serde_json::to_string(&res).unwrap_or_default(), false)
                }
                "generate_study_pack" => {
                    let topic = arguments["topic"].as_str().unwrap_or("Study Guide");
                    let persisted_scope = if let Some(ref repo) = self.learn_repo {
                        repo.get_source_scope(&plan_id).await.ok().flatten()
                    } else {
                        None
                    };
                    let scope = persisted_scope
                        .or_else(|| self.store.get_scope(&plan_id))
                        .unwrap_or_else(|| SourceScope::new(plan_id.clone(), true, Vec::new()));
                    let pack = generate_study_pack(topic, &scope, unix_timestamp_secs());
                    self.store.set_study_pack(&pack);
                    let _ = self.plans.upsert_plan(pack.plan.clone()).await;
                    if let Some(ref repo) = self.learn_repo {
                        let _ = repo.upsert_learn_progress(pack.node_meta.clone()).await;
                        let _ = repo.upsert_learn_flashcards(pack.flashcards.clone()).await;
                    }
                    (
                        json!({
                            "topic": pack.topic,
                            "flashcards": pack.flashcards.len(),
                            "steps": pack.plan.steps.len(),
                            "mermaid_ready": true,
                        })
                        .to_string(),
                        false,
                    )
                }
                other => (format!("Unknown learn tool '{other}'"), true),
            };

            Ok(NativeToolCallResult {
                result: ToolExecutionResult {
                    tool_call_id,
                    content,
                    is_error,
                },
                staged_edit: None,
            })
        })
    }
}

fn is_readable_text_source(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown"
                    | "txt"
                    | "csv"
                    | "rs"
                    | "py"
                    | "js"
                    | "ts"
                    | "toml"
                    | "json"
                    | "html"
                    | "tex"
            )
        })
}

fn read_source_text_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    if !is_readable_text_source(path) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let slice = &bytes[..bytes.len().min(max_bytes)];
    std::str::from_utf8(slice).ok().map(str::to_owned)
}

fn query_keywords(query: &str) -> Vec<String> {
    query
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| tok.len() >= 3)
        .filter(|tok| {
            !matches!(
                *tok,
                "que"
                    | "com"
                    | "uma"
                    | "por"
                    | "para"
                    | "the"
                    | "and"
                    | "for"
                    | "are"
                    | "what"
                    | "como"
                    | "qual"
                    | "quais"
                    | "sobre"
                    | "from"
                    | "this"
                    | "that"
                    | "dos"
                    | "das"
            )
        })
        .map(str::to_owned)
        .collect()
}

/// Reads grounded line-numbered excerpts (`[src-xx, l.N] ...`) strictly from one `SourceRef`.
fn extract_excerpts_from_text(
    source_id: &str,
    text: &str,
    query: &str,
    max_excerpts: usize,
) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    if query.trim().is_empty() {
        return lines
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
            .take(max_excerpts)
            .map(|(i, l)| format!("[{}, l.{}] {}", source_id, i + 1, l.trim()))
            .collect();
    }

    let keywords = query_keywords(query);
    if keywords.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize, &str)> = lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let low = trimmed.to_ascii_lowercase();
            let hits = keywords
                .iter()
                .filter(|kw| low.contains(kw.as_str()))
                .count();
            (hits > 0).then_some((hits, idx, trimmed))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(max_excerpts)
        .map(|(_, idx, line)| {
            let short: String = line.chars().take(240).collect();
            format!("[{}, l.{}] {short}", source_id, idx + 1)
        })
        .collect()
}

fn read_source_excerpts(
    source: &SourceRef,
    query: &str,
    max_excerpts: usize,
    max_bytes: usize,
) -> Vec<String> {
    let Some(text) = read_source_text_bounded(&source.path, max_bytes) else {
        return Vec::new();
    };
    extract_excerpts_from_text(&source.id, &text, query, max_excerpts)
}

fn extract_key_lines_from_scope(scope: &SourceScope, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for src in &scope.sources {
        let Some(text) = read_source_text_bounded(&src.path, 64 * 1024) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.len() >= 18
                && (trimmed.starts_with("## ")
                    || trimmed.starts_with("- ")
                    || trimmed.starts_with("* ")
                    || trimmed.contains(':'))
            {
                let clean: String = trimmed.chars().take(180).collect();
                out.push(format!("{clean} [{}, l.{}]", src.id, idx + 1));
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

fn extract_flashcard_templates_from_scope(
    scope: &SourceScope,
    limit: usize,
) -> Vec<(String, String, u8)> {
    let mut out = Vec::new();
    for src in &scope.sources {
        let Some(text) = read_source_text_bounded(&src.path, 64 * 1024) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim().trim_start_matches(['-', '*', ' ']);
            let Some((term, def)) = trimmed.split_once(':') else {
                continue;
            };
            let term = term.trim().trim_matches('*');
            let def = def.trim();
            if term.len() >= 3 && term.len() <= 60 && def.len() >= 10 && !term.starts_with("http") {
                out.push((
                    format!("What is {term} according to [{}]?", src.id),
                    format!("{def} [{}, l.{}]", src.id, idx + 1),
                    2u8,
                ));
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// Computes a lightweight deterministic display digest (FNV-1a 64-bit hex) for source provenance.
#[must_use]
pub fn source_digest_hex(path: &Path, bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.to_string_lossy().as_bytes().iter().chain(bytes.iter()) {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Summary card metadata rendered on `Learn Home` (`Task 97210`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnNotebookSummary {
    pub plan_id: PlanId,
    pub conversation_id: Option<ConversationId>,
    pub project_id: Option<ProjectId>,
    pub title: String,
    pub source_count: usize,
    pub mastered_lessons: usize,
    pub total_lessons: usize,
    pub streak_days: u32,
    pub due_flashcards: usize,
    pub updated_at: i64,
}

/// Complete hydrated Study Notebook snapshot transferred from core/storage to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnNotebookSnapshot {
    pub summary: LearnNotebookSummary,
    pub scope: SourceScope,
    pub pack: StudyPack,
    pub audio_overview: Option<AudioOverviewResult>,
}

/// Typed user intents dispatched from `Learn Home` (`Task 97210`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnHomeAction {
    OpenNotebook {
        plan_id: PlanId,
    },
    StartDailyReview,
    CreateSourceNotebook {
        topic: String,
        project_id: Option<ProjectId>,
        #[serde(default)]
        source_paths: Vec<PathBuf>,
    },
    CreateProjectPath {
        topic: String,
        project_id: Option<ProjectId>,
    },
    LearnFromWorkspace {
        topic: String,
        project_id: Option<ProjectId>,
        source_path: Option<String>,
    },
}

/// Deterministic multiple-choice quiz item derived from a notebook's own flashcards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuizQuestion {
    pub prompt: String,
    pub options: Vec<String>,
    pub correct_index: usize,
    pub source_ref: String,
}

/// Builds grounded multiple-choice questions strictly from the notebook's flashcards
/// (zero extra LLM calls, zero hardcoded trivia). Returns an empty vector when fewer than
/// 2 distinct cards exist.
fn is_boilerplate_meta_flashcard(card: &Flashcard) -> bool {
    let f = card.front.to_ascii_lowercase();
    let b = card.back.to_ascii_lowercase();
    f.contains("which source in this notebook anchors key definitions")
        || f.contains("what is the primary goal covered in")
        || f.contains("how should learn mode handle a question")
        || f.contains("what hint progression does the socratic tutor follow")
        || f.contains("how do you prove mastery of the capstone")
        || b.contains("l1 nudge -> l2 concept")
        || b.contains("learn__verify_submission")
        || b.contains("primary reference: [")
        || b.contains("review the executive summary and main objective")
        || b.contains("state explicitly that the fact is absent from the active notebook sources")
}

#[must_use]
pub fn build_quiz_from_flashcards(flashcards: &[Flashcard]) -> Vec<QuizQuestion> {
    let filtered: Vec<&Flashcard> = flashcards
        .iter()
        .filter(|c| !is_boilerplate_meta_flashcard(c))
        .collect();
    if filtered.len() < 2 {
        return Vec::new();
    }
    let mut questions = Vec::with_capacity(filtered.len());
    for (idx, card) in filtered.iter().enumerate() {
        let correct = card.back.trim();
        let prompt = card.front.trim();
        if prompt.is_empty() || correct.is_empty() {
            continue;
        }
        let mut options = vec![correct.to_owned()];
        for offset in 1..filtered.len() {
            if options.len() >= 4 {
                break;
            }
            let cand = filtered[(idx + offset) % filtered.len()].back.trim();
            if !cand.is_empty() && !options.iter().any(|existing| existing == cand) {
                options.push(cand.to_owned());
            }
        }
        if options.len() < 2 {
            continue;
        }
        // Rotate deterministically so the right answer isn't always option A.
        let rotate = (idx * 3 + 1) % options.len();
        options.rotate_right(rotate);
        questions.push(QuizQuestion {
            prompt: prompt.to_owned(),
            options,
            correct_index: rotate,
            source_ref: card.source_ref.clone(),
        });
    }
    questions
}

/// Counts flashcards whose SM-2 `due_at` timestamp is at or before `now_secs`.
#[must_use]
pub fn total_due_flashcards(cards: &[Flashcard], now_secs: i64) -> usize {
    cards.iter().filter(|c| c.due_at <= now_secs).count()
}

/// Builds a [`LearnNotebookSummary`] deterministically from a `StudyPack` and its `SourceScope`.
#[must_use]
pub fn derive_notebook_summary(
    scope: &SourceScope,
    pack: &StudyPack,
    conversation_id: Option<ConversationId>,
    project_id: Option<ProjectId>,
    now_secs: i64,
) -> LearnNotebookSummary {
    let mastered_lessons = pack
        .node_meta
        .iter()
        .filter(|m| m.mastery_state == MasteryState::Mastered)
        .count();
    let total_lessons = pack.plan.steps.len();
    let due_flashcards = total_due_flashcards(&pack.flashcards, now_secs);
    let updated_at = pack
        .node_meta
        .iter()
        .filter_map(|m| m.last_verified_at)
        .max()
        .unwrap_or(now_secs);
    let streak_days = if mastered_lessons > 0 { 1 } else { 0 };
    LearnNotebookSummary {
        plan_id: scope.plan_id.clone(),
        conversation_id,
        project_id,
        title: pack.topic.clone(),
        source_count: scope.sources.len(),
        mastered_lessons,
        total_lessons,
        streak_days,
        due_flashcards,
        updated_at,
    }
}

/// Real UTF-8 text extracted from a locked [`SourceRef`] (PDF via `pdftotext`, Markdown, TXT, CSV, code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedSourceDoc {
    pub source_id: String,
    pub label: String,
    pub text: String,
}

const MAX_TOTAL_PROMPT_SOURCE_CHARS: usize = 12_000;
const MAX_PER_SOURCE_CHARS: usize = 4_500;

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_owned();
    }
    let mut out: String = input.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Built-in small-model-optimized Study Pack Generation Skill (`System` instruction).
///
/// Teaches 2B–8B local models to extract concrete concepts, sequential learning steps,
/// and active-recall flashcards grounded in `[src-xx]` citations as strict JSON.
pub const STUDY_PACK_SKILL_PROMPT: &str = "\
You are Kestrel's Study Pack Architect skill.\n\
Task: Transform the provided source excerpts into a structured, practical study pack.\n\
Output rules:\n\
1. Emit ONLY a single valid JSON object matching the schema. No markdown fences, no commentary, no <think> text.\n\
2. Match the language of the user topic and source text (e.g. write in Portuguese if the topic or source is in Portuguese).\n\
3. Every lesson title must be specific to the topic/document (never generic titles like 'Read Study Guide').\n\
4. Every flashcard must test a real concept, term, rule, or example from the sources and include a short citation such as [src-01].\n\
5. Never invent facts absent from the sources; keep explanations crisp and beginner-friendly.";

/// Returns the strict OpenAI / llama.cpp JSON Schema enforcing valid Study Pack output via GBNF decoding.
#[must_use]
pub fn study_pack_json_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["study_guide_markdown", "lessons", "flashcards"],
        "properties": {
            "study_guide_markdown": {
                "type": "string",
                "description": "Concise structured Markdown study guide grounded in [src-xx] citations."
            },
            "lessons": {
                "type": "array",
                "minItems": 4,
                "maxItems": 6,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "kind", "summary"],
                    "properties": {
                        "title": { "type": "string" },
                        "kind": {
                            "type": "string",
                            "enum": ["study_guide", "concept", "flashcard_deck", "micro_exercise", "project_capstone"]
                        },
                        "summary": { "type": "string" }
                    }
                }
            },
            "flashcards": {
                "type": "array",
                "minItems": 4,
                "maxItems": 8,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["front", "back", "source_ref"],
                    "properties": {
                        "front": { "type": "string" },
                        "back": { "type": "string" },
                        "source_ref": { "type": "string" }
                    }
                }
            }
        }
    })
}

/// Target output language for generated Learn Study Packs and guided tutor prompts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnLanguage {
    #[default]
    Auto,
    PtBr,
    En,
    Es,
    Fr,
}

impl LearnLanguage {
    pub const ALL: [Self; 5] = [Self::Auto, Self::PtBr, Self::En, Self::Es, Self::Fr];

    /// User-facing selector label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::PtBr => "Português (BR)",
            Self::En => "English",
            Self::Es => "Español",
            Self::Fr => "Français",
        }
    }

    /// Explicit instruction injected into generation prompts when a language is pinned.
    #[must_use]
    pub const fn prompt_instruction(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::PtBr => Some(
                "CRITICAL LANGUAGE REQUIREMENT: Write ALL titles, summaries, study_guide_markdown, flashcard fronts, and flashcard backs strictly in Brazilian Portuguese (Português do Brasil), even if the sources or schema examples are in another language.",
            ),
            Self::En => Some(
                "CRITICAL LANGUAGE REQUIREMENT: Write ALL titles, summaries, study_guide_markdown, flashcard fronts, and flashcard backs strictly in English, even if the sources are in another language.",
            ),
            Self::Es => Some(
                "CRITICAL LANGUAGE REQUIREMENT: Write ALL titles, summaries, study_guide_markdown, flashcard fronts, and flashcard backs strictly in Spanish (Español), even if the sources or schema examples are in another language.",
            ),
            Self::Fr => Some(
                "CRITICAL LANGUAGE REQUIREMENT: Write ALL titles, summaries, study_guide_markdown, flashcard fronts, and flashcard backs strictly in French (Français), even if the sources or schema examples are in another language.",
            ),
        }
    }

    /// Short suffix for interactive tutor prompts when a language is pinned.
    #[must_use]
    pub const fn tutor_directive(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::PtBr => Some("(Responda em Português do Brasil.)"),
            Self::En => Some("(Respond in English.)"),
            Self::Es => Some("(Responde en Español.)"),
            Self::Fr => Some("(Réponds en Français.)"),
        }
    }
}

/// Builds a concise, small-model-friendly JSON prompt grounded strictly in `docs`.
#[must_use]
pub fn build_study_pack_prompt(topic: &str, docs: &[ExtractedSourceDoc]) -> String {
    build_study_pack_prompt_with_language(topic, docs, LearnLanguage::Auto)
}

/// Builds a concise, small-model-friendly JSON prompt grounded strictly in `docs`
/// with an explicit output language override when `language` is not [`LearnLanguage::Auto`].
#[must_use]
pub fn build_study_pack_prompt_with_language(
    topic: &str,
    docs: &[ExtractedSourceDoc],
    language: LearnLanguage,
) -> String {
    let clean_topic = strip_learn_prefix(topic);
    let mut remaining = MAX_TOTAL_PROMPT_SOURCE_CHARS;
    let mut excerpts = String::new();
    for doc in docs {
        if remaining == 0 {
            break;
        }
        let budget = remaining.min(MAX_PER_SOURCE_CHARS);
        let snippet = truncate_chars(doc.text.trim(), budget);
        if snippet.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(snippet.chars().count());
        excerpts.push_str(&format!(
            "\n### [{}] {}\n{}\n",
            doc.source_id, doc.label, snippet
        ));
    }

    let source_block = if excerpts.trim().is_empty() {
        "(No readable source text was attached; build a concise introductory study plan for the topic.)"
            .to_owned()
    } else {
        excerpts
    };
    let lang_block = language
        .prompt_instruction()
        .map(|s| format!("{s}\n"))
        .unwrap_or_default();

    format!(
        "{lang_block}Create a Study Pack for the topic: \"{clean_topic}\".\n\
         Example valid JSON shape:\n\
         {{\"study_guide_markdown\":\"# Intro\\n- Concept [src-01]\",\"lessons\":[{{\"title\":\"Basics\",\"kind\":\"study_guide\",\"summary\":\"Understand fundamentals\"}}],\"flashcards\":[{{\"front\":\"What is X?\",\"back\":\"X is ... [src-01]\",\"source_ref\":\"[src-01]\"}}]}}\n\
         \nSource Excerpts:{source_block}"
    )
}

/// Builds a single bounded JSON-repair prompt when a small model's first Study Pack output fails to parse.
#[must_use]
pub fn build_study_pack_repair_prompt(invalid_output: &str) -> String {
    let sample = truncate_chars(invalid_output.trim(), 3_000);
    format!(
        "Convert the following text into ONLY a valid JSON object matching the exact schema \
         (keys: study_guide_markdown, lessons[{{title, kind, summary}}], flashcards[{{front, back, source_ref}}]). \
         Do not include markdown fences or extra prose:\n\n{sample}"
    )
}

#[derive(Debug, Deserialize)]
struct GeneratedPackJson {
    #[serde(default)]
    study_guide_markdown: String,
    #[serde(default)]
    lessons: Vec<GeneratedLessonJson>,
    #[serde(default)]
    flashcards: Vec<GeneratedFlashcardJson>,
}

#[derive(Debug, Deserialize)]
struct GeneratedLessonJson {
    title: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    summary: String,
}

#[derive(Debug, Deserialize)]
struct GeneratedFlashcardJson {
    front: String,
    back: String,
    #[serde(default)]
    source_ref: String,
}

fn strip_think_blocks(raw: &str) -> String {
    let mut cur = raw.to_owned();
    while let Some(start) = cur.find("<think>") {
        if let Some(rel_end) = cur[start..].find("</think>") {
            let end = start + rel_end + "</think>".len();
            cur.replace_range(start..end, "");
        } else {
            cur.truncate(start);
            break;
        }
    }
    cur
}

fn extract_json_object_slice(raw: &str) -> Option<(usize, usize)> {
    let trimmed = raw.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end >= start).then_some((start, end))
}

/// Parses model JSON output (tolerating `<think>...</think>` tags and markdown fences)
/// into a validated, prerequisite-ordered [`StudyPack`].
#[must_use]
pub fn parse_generated_study_pack_json(
    raw: &str,
    topic: &str,
    scope: &SourceScope,
    now_secs: i64,
) -> Option<StudyPack> {
    let cleaned = strip_think_blocks(raw);
    let trimmed = cleaned.trim();
    let (start, end) = extract_json_object_slice(trimmed)?;
    let json_slice = &trimmed[start..=end];
    let parsed: GeneratedPackJson = serde_json::from_str(json_slice).ok()?;

    let valid_cards: Vec<_> = parsed
        .flashcards
        .into_iter()
        .filter(|c| !c.front.trim().is_empty() && !c.back.trim().is_empty())
        .collect();
    let valid_lessons: Vec<_> = parsed
        .lessons
        .into_iter()
        .filter(|l| !l.title.trim().is_empty())
        .collect();
    if valid_cards.is_empty() && valid_lessons.is_empty() {
        return None;
    }

    let mut base = generate_study_pack(topic, scope, now_secs);
    let default_ref = scope
        .sources
        .first()
        .map(|s| format!("[{}]", s.id))
        .unwrap_or_else(|| "[src-01]".to_owned());

    if !parsed.study_guide_markdown.trim().is_empty() {
        base.study_guide_markdown = parsed.study_guide_markdown.trim().to_owned();
    }

    if !valid_lessons.is_empty() {
        let mut steps = Vec::with_capacity(valid_lessons.len());
        let mut meta = Vec::with_capacity(valid_lessons.len());
        let mut mermaid = String::from("flowchart TD\n");
        let source_ids: Vec<String> = scope.sources.iter().map(|s| s.id.clone()).collect();

        for (i, lesson) in valid_lessons.iter().enumerate() {
            let id = format!("learn-{}", i + 1);
            let deps = if i == 0 {
                Vec::new()
            } else {
                vec![format!("learn-{i}")]
            };
            let kind = LearnNodeKind::from_db_str(&lesson.kind);
            let clean_title = lesson.title.trim().to_owned();
            let short_desc = if lesson.summary.trim().is_empty() {
                kind.label().to_owned()
            } else {
                lesson.summary.trim().to_owned()
            };
            steps.push(PlanStepItem {
                id: id.clone(),
                order: i + 1,
                title: clean_title.clone(),
                short_description: short_desc,
                detailed_description: String::new(),
                expected_actions: Vec::new(),
                operation_class: PlanOperationClass::ReadOnly,
                depends_on: deps,
                expected_files: Vec::new(),
                risks: Vec::new(),
                completion_criteria: vec!["Completed in Learn Workspace".to_owned()],
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            });
            meta.push(LearnNodeMeta {
                plan_id: scope.plan_id.clone(),
                task_id: id.clone(),
                node_kind: kind,
                attempts: 0,
                hints_used: 0,
                mastery_state: if i == 0 {
                    MasteryState::Available
                } else {
                    MasteryState::Locked
                },
                last_verified_at: None,
                source_refs: source_ids.clone(),
            });
            let safe_lbl = clean_title.replace('"', "'");
            if i == 0 {
                mermaid.push_str(&format!("  n1[\"{safe_lbl}\"]\n"));
            } else {
                mermaid.push_str(&format!("  n{} --> n{}[\"{safe_lbl}\"]\n", i, i + 1));
            }
        }
        base.plan.steps = steps;
        base.node_meta = meta;
        base.concept_map_mermaid = mermaid;
    }

    if !valid_cards.is_empty() {
        base.flashcards = valid_cards
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                let source_ref = if c.source_ref.trim().is_empty() {
                    default_ref.clone()
                } else {
                    let r = c.source_ref.trim();
                    if r.starts_with('[') && r.ends_with(']') {
                        r.to_owned()
                    } else {
                        format!("[{r}]")
                    }
                };
                Flashcard {
                    id: format!("{}-fc-{}", scope.plan_id.as_str(), i + 1),
                    plan_id: scope.plan_id.clone(),
                    front: c.front.trim().to_owned(),
                    back: c.back.trim().to_owned(),
                    difficulty: 2,
                    source_ref,
                    ease_factor: 2.5,
                    interval_days: 1,
                    repetitions: 0,
                    due_at: now_secs,
                    last_correct: None,
                }
            })
            .collect();
    }

    Some(base)
}

/// Deterministic fallback building a real excerpt-grounded [`StudyPack`] directly from extracted
/// document text when no model is loaded or JSON generation fails.
#[must_use]
pub fn generate_study_pack_from_extracted_docs(
    topic: &str,
    scope: &SourceScope,
    docs: &[ExtractedSourceDoc],
    now_secs: i64,
) -> StudyPack {
    let mut pack = generate_study_pack(topic, scope, now_secs);
    if docs.is_empty() {
        return pack;
    }

    let mut guide = format!(
        "# Guia de Estudo — {}\n\n\
         > Extraído localmente de {} fonte(s) bloqueada(s).\n\n",
        pack.topic,
        docs.len()
    );
    let mut key_points: Vec<(String, String, String)> = Vec::new();

    for doc in docs {
        guide.push_str(&format!("## [{}] {}\n\n", doc.source_id, doc.label));
        let lines: Vec<&str> = doc
            .text
            .lines()
            .map(str::trim)
            .filter(|l| l.chars().count() >= 24 && !l.starts_with('%'))
            .take(12)
            .collect();
        if lines.is_empty() {
            guide.push_str("- *(Nenhum trecho textual legível encontrado neste arquivo.)*\n\n");
            continue;
        }
        for line in &lines {
            let short = truncate_chars(line, 240);
            guide.push_str(&format!("- {short} [{}]\n", doc.source_id));
            if key_points.len() < 6 {
                key_points.push((doc.source_id.clone(), doc.label.clone(), short));
            }
        }
        guide.push('\n');
    }

    pack.study_guide_markdown = guide;
    let source_ids: Vec<String> = scope.sources.iter().map(|s| s.id.clone()).collect();
    let first_label = docs
        .first()
        .map(|d| d.label.as_str())
        .unwrap_or("fonte anexada");
    let topic_label = strip_learn_prefix(topic);
    let fallback_lessons = [
        (
            format!("Ler guia: {first_label}"),
            LearnNodeKind::StudyGuide,
            "Revisar os principais pontos extraídos das fontes.",
        ),
        (
            format!("Conceitos-chave de {topic_label}"),
            LearnNodeKind::Concept,
            "Conferir definições e relações nos trechos citados.",
        ),
        (
            format!("Revisar flashcards ({} fonte(s))", docs.len()),
            LearnNodeKind::FlashcardDeck,
            "Praticar recordação ativa na aba Prática.",
        ),
        (
            format!("Micro-exercício: {topic_label}"),
            LearnNodeKind::MicroExercise,
            "Responder com suas palavras e validar no Tutor.",
        ),
        (
            format!("Síntese prática: {topic_label}"),
            LearnNodeKind::ProjectCapstone,
            "Consolidar o aprendizado com base nas fontes.",
        ),
    ];
    let mut mermaid = String::from("flowchart TD\n");
    pack.plan.steps.clear();
    pack.node_meta.clear();
    for (i, (title, kind, summary)) in fallback_lessons.into_iter().enumerate() {
        let id = format!("learn-{}", i + 1);
        let deps = if i == 0 {
            Vec::new()
        } else {
            vec![format!("learn-{i}")]
        };
        pack.plan.steps.push(PlanStepItem {
            id: id.clone(),
            order: i + 1,
            title: title.clone(),
            short_description: summary.to_owned(),
            detailed_description: String::new(),
            expected_actions: Vec::new(),
            operation_class: PlanOperationClass::ReadOnly,
            depends_on: deps,
            expected_files: Vec::new(),
            risks: Vec::new(),
            completion_criteria: vec!["Concluído no Learn Workspace".to_owned()],
            status: PlanItemStatus::Pending,
            actual_summary: None,
            non_idempotent: false,
            evidence: Vec::new(),
            blocked_reason: None,
        });
        pack.node_meta.push(LearnNodeMeta {
            plan_id: scope.plan_id.clone(),
            task_id: id,
            node_kind: kind,
            attempts: 0,
            hints_used: 0,
            mastery_state: if i == 0 {
                MasteryState::Available
            } else {
                MasteryState::Locked
            },
            last_verified_at: None,
            source_refs: source_ids.clone(),
        });
        let safe = title.replace('"', "'");
        if i == 0 {
            mermaid.push_str(&format!("  n1[\"{safe}\"]\n"));
        } else {
            mermaid.push_str(&format!("  n{} --> n{}[\"{safe}\"]\n", i, i + 1));
        }
    }
    pack.concept_map_mermaid = mermaid;
    if !key_points.is_empty() {
        pack.flashcards = key_points
            .into_iter()
            .enumerate()
            .map(|(i, (src_id, label, excerpt))| Flashcard {
                id: format!("{}-fc-{}", scope.plan_id.as_str(), i + 1),
                plan_id: scope.plan_id.clone(),
                front: format!(
                    "O que diz o ponto {} extraído de {} [{}]?",
                    i + 1,
                    label,
                    src_id
                ),
                back: excerpt,
                difficulty: 2,
                source_ref: format!("[{src_id}]"),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: now_secs,
                last_correct: None,
            })
            .collect();
    }
    pack
}

#[cfg(test)]
mod quiz_tests {
    use super::*;

    #[test]
    fn build_quiz_from_flashcards_uses_real_cards_and_rotates_correct_index() {
        let cards = vec![
            Flashcard {
                id: "1".into(),
                plan_id: PlanId::new("p1"),
                front: "O que é uma variável em Python?".into(),
                back: "Um nome que referencia um valor em memória.".into(),
                difficulty: 1,
                source_ref: "src-01".into(),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: 0,
                last_correct: None,
            },
            Flashcard {
                id: "2".into(),
                plan_id: PlanId::new("p1"),
                front: "O que é uma lista?".into(),
                back: "Uma coleção ordenada e mutável de itens.".into(),
                difficulty: 1,
                source_ref: "src-01".into(),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: 0,
                last_correct: None,
            },
            Flashcard {
                id: "3".into(),
                plan_id: PlanId::new("p1"),
                front: "O que é uma tupla?".into(),
                back: "Uma coleção ordenada e imutável.".into(),
                difficulty: 1,
                source_ref: "src-02".into(),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: 0,
                last_correct: None,
            },
        ];
        let quiz = build_quiz_from_flashcards(&cards);
        assert_eq!(quiz.len(), 3);
        for (i, q) in quiz.iter().enumerate() {
            assert_eq!(q.prompt, cards[i].front);
            assert_eq!(q.options.len(), 3);
            assert_eq!(q.options[q.correct_index], cards[i].back);
            assert_eq!(q.source_ref, cards[i].source_ref);
        }
        assert!(build_quiz_from_flashcards(&cards[..1]).is_empty());
    }

    #[test]
    fn study_pack_prompt_injects_language_directive_when_pinned() {
        let auto = build_study_pack_prompt_with_language("Python", &[], LearnLanguage::Auto);
        assert!(!auto.contains("CRITICAL LANGUAGE REQUIREMENT"));

        let pt = build_study_pack_prompt_with_language("Python", &[], LearnLanguage::PtBr);
        assert!(pt.contains("CRITICAL LANGUAGE REQUIREMENT"));
        assert!(pt.contains("Português do Brasil"));
    }

    #[test]
    fn quiz_filters_legacy_boilerplate_meta_flashcards() {
        let cards = vec![
            Flashcard {
                id: "meta-1".into(),
                plan_id: PlanId::new("p1"),
                front: "Which source in this notebook anchors key definitions for Python?".into(),
                back: "Primary reference: [src-01].".into(),
                difficulty: 1,
                source_ref: "src-01".into(),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: 0,
                last_correct: None,
            },
            Flashcard {
                id: "meta-2".into(),
                plan_id: PlanId::new("p1"),
                front: "What hint progression does the Socratic tutor follow?".into(),
                back: "L1 Nudge -> L2 Concept -> L3 Partial Snippet".into(),
                difficulty: 2,
                source_ref: "src-01".into(),
                ease_factor: 2.5,
                interval_days: 1,
                repetitions: 0,
                due_at: 0,
                last_correct: None,
            },
        ];
        assert!(build_quiz_from_flashcards(&cards).is_empty());
    }

    #[test]
    fn parse_source_citations_handles_multibyte_utf8_brackets_without_panic() {
        let text = "Veja [seção 2], [ação rápida] e [src-01, p.12] além de [src-02].";
        let citations = parse_source_citations(text);
        assert_eq!(citations.len(), 2);
        assert_eq!(citations[0].source_id, "src-01");
        assert_eq!(citations[0].locator.as_deref(), Some("p.12"));
        assert_eq!(citations[1].source_id, "src-02");
    }

    #[test]
    fn learn_retrieve_sources_classifies_as_safe_read() {
        let cls = crate::permissions::classify_tool_operation(
            "learn",
            "retrieve_sources",
            "learn__retrieve_sources",
            ToolSafetyClass::ReadOnly,
            &json!({"query": "Python"}),
            false,
        );
        assert_eq!(cls.category, crate::permissions::OperationCategory::Read);
        assert!(!cls.is_external_mutation);

        let mgr = crate::permissions::PermissionManager::from_settings(
            crate::domain::ToolApprovalMode::AutoApproveSafeReads,
            &std::collections::BTreeMap::new(),
        );
        let decision = mgr.evaluate(
            &crate::permissions::PermissionRequest {
                conversation_id: None,
                project_id: None,
                project_label: None,
                server_id: "native-learn".to_owned(),
                server_name: "Learn Mode".to_owned(),
                tool_name: "retrieve_sources".to_owned(),
                qualified_name: "learn__retrieve_sources".to_owned(),
                safety_class: ToolSafetyClass::ReadOnly,
                category: cls.category,
                arguments: json!({"query": "Python"}),
                target_rel_path: None,
                target_exists: false,
                is_staged_artifact: false,
                is_external_mutation: false,
                is_low_risk_validation: cls.is_low_risk_validation,
                web_search_enabled: false,
                external_service: None,
                source_authority: crate::goal_integrity::InstructionAuthority::User,
            },
            None,
        );
        assert!(matches!(
            decision,
            crate::permissions::PermissionDecision::Allow { .. }
        ));
        assert!(cls.is_low_risk_validation);
    }
}
