//! Deterministic Tool Intent Detection Engine (Section 1).
//!
//! Combines multi-language action-announcement patterns (English + Portuguese built-in,
//! extensible via [`IntentPatternRegistry::register_language_pack`]), registered tool
//! capabilities, active plan step / Goal Contract context, and rigorous **False Positive
//! Prevention** (hypothetical, explanatory, quoted, questions, negations, and already-completed
//! reports).
//!
//! Security invariant: this engine NEVER authorizes or executes tools; it only produces a
//! deterministic [`ToolIntentDetection`] signal for downstream validation and recovery.

use serde::{Deserialize, Serialize};

use crate::domain::ToolDefinition;
use crate::goal_integrity::GoalContract;
use crate::plan_mode::PlanStepItem;
use crate::tool_reliability::contracts::{
    ToolIntentCategory, infer_tool_capabilities, matching_tools_for_category,
};

/// Single linguistic rule matching an announced action for a [`ToolIntentCategory`].
#[derive(Debug, Clone, PartialEq)]
pub struct IntentPatternRule {
    pub id: String,
    pub language: String,
    pub category: ToolIntentCategory,
    /// Future/imminent action introducers (e.g. `"i'll"`, `"vou"`, `"let me"`).
    pub action_prefixes: Vec<String>,
    /// Action verbs/target phrases (e.g. `"search the web"`, `"pesquisar na internet"`).
    pub action_phrases: Vec<String>,
    /// Base signal weight (`0.0..=1.0`).
    pub weight: f32,
}

/// Extensible multi-language pattern pack for [`IntentPatternRegistry`].
#[derive(Debug, Clone, PartialEq)]
pub struct IntentLanguagePack {
    pub language: String,
    pub language_markers: Vec<String>,
    pub future_action_markers: Vec<String>,
    pub negation_markers: Vec<String>,
    pub hypothetical_markers: Vec<String>,
    pub explanatory_markers: Vec<String>,
    pub question_offer_markers: Vec<String>,
    pub past_completed_markers: Vec<String>,
    pub rules: Vec<IntentPatternRule>,
}

/// Configurable deterministic confidence weights for [`ToolIntentDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IntentScoringConfig {
    pub future_action_bonus: f32,
    pub target_identifier_bonus: f32,
    pub registered_tool_bonus: f32,
    pub pending_plan_step_bonus: f32,
    pub prior_tool_momentum_bonus: f32,
    pub trailing_ellipsis_or_colon_bonus: f32,
    pub min_confidence_threshold: f32,
}

impl Default for IntentScoringConfig {
    fn default() -> Self {
        Self {
            future_action_bonus: 0.24,
            target_identifier_bonus: 0.14,
            registered_tool_bonus: 0.16,
            pending_plan_step_bonus: 0.18,
            prior_tool_momentum_bonus: 0.08,
            trailing_ellipsis_or_colon_bonus: 0.12,
            min_confidence_threshold: 0.55,
        }
    }
}

/// Reason a candidate announcement was suppressed by False Positive Prevention (Section 1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuppressionReason {
    AlreadyEmittedStructuralCall,
    NegatedOrDeclined,
    HypotheticalOrConditional,
    ExplanatoryOrDocumentation,
    QuotedOrCodeOnly,
    AskingUserPermissionOrQuestion,
    AlreadyCompletedReport,
    NoCompatibleToolRegistered,
    BelowConfidenceThreshold,
}

/// Structured output of [`ToolIntentDetector::detect`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolIntentDetection {
    pub category: ToolIntentCategory,
    pub confidence: f32,
    pub detected_language: String,
    pub signals: Vec<String>,
    pub candidate_tools: Vec<String>,
    pub matched_excerpt: String,
    pub suppressed: bool,
    pub suppression_reason: Option<SuppressionReason>,
}

/// Execution context supplied to [`ToolIntentDetector::detect`].
#[derive(Debug, Clone, Default)]
pub struct IntentDetectionContext<'a> {
    pub available_tools: &'a [ToolDefinition],
    pub pending_plan_step: Option<&'a PlanStepItem>,
    pub goal_contract: Option<&'a GoalContract>,
    pub prior_tool_names: &'a [String],
    pub already_emitted_tool_calls: bool,
}

/// Extensible registry of language packs and intent rules.
#[derive(Debug, Clone)]
pub struct IntentPatternRegistry {
    packs: Vec<IntentLanguagePack>,
}

impl Default for IntentPatternRegistry {
    fn default() -> Self {
        Self::with_builtin_packs()
    }
}

impl IntentPatternRegistry {
    #[must_use]
    pub fn with_builtin_packs() -> Self {
        let mut reg = Self { packs: Vec::new() };
        reg.register_language_pack(english_pack());
        reg.register_language_pack(portuguese_pack());
        reg
    }

    pub fn register_language_pack(&mut self, pack: IntentLanguagePack) {
        self.packs
            .retain(|existing| existing.language != pack.language);
        self.packs.push(pack);
    }

    #[must_use]
    pub fn languages(&self) -> Vec<&str> {
        self.packs.iter().map(|p| p.language.as_str()).collect()
    }

    #[must_use]
    pub fn packs(&self) -> &[IntentLanguagePack] {
        &self.packs
    }
}

/// Deterministic multi-signal Tool Intent Detection Engine.
#[derive(Debug, Clone)]
pub struct ToolIntentDetector {
    registry: IntentPatternRegistry,
    scoring: IntentScoringConfig,
}

impl Default for ToolIntentDetector {
    fn default() -> Self {
        Self::new(
            IntentPatternRegistry::with_builtin_packs(),
            IntentScoringConfig::default(),
        )
    }
}

impl ToolIntentDetector {
    #[must_use]
    pub fn new(registry: IntentPatternRegistry, scoring: IntentScoringConfig) -> Self {
        Self { registry, scoring }
    }

    #[must_use]
    pub fn scoring(&self) -> IntentScoringConfig {
        self.scoring
    }

    #[must_use]
    pub fn with_threshold(mut self, threshold: f32) -> Self {
        self.scoring.min_confidence_threshold = threshold.clamp(0.0, 1.0);
        self
    }

    /// Evaluates `response_text` against available tools, plan step, Goal Contract, and
    /// prior tool history. Returns `None` when the text shows no tool-action announcement.
    #[must_use]
    pub fn detect(
        &self,
        response_text: &str,
        ctx: &IntentDetectionContext<'_>,
    ) -> Option<ToolIntentDetection> {
        let trimmed = response_text.trim();
        if trimmed.is_empty() {
            return None;
        }

        if ctx.already_emitted_tool_calls {
            return Some(ToolIntentDetection {
                category: ToolIntentCategory::GenericToolIntent,
                confidence: 0.0,
                detected_language: detect_language(&self.registry, trimmed),
                signals: vec!["structural_tool_call_already_present".to_owned()],
                candidate_tools: Vec::new(),
                matched_excerpt: String::new(),
                suppressed: true,
                suppression_reason: Some(SuppressionReason::AlreadyEmittedStructuralCall),
            });
        }

        // Strip fenced code blocks and quoted lines before inspecting announcements so
        // documentation examples or quoted instructions do not trigger false positives.
        let non_quoted_lines = extract_unquoted_prose_lines(trimmed);
        if non_quoted_lines.is_empty() {
            return Some(ToolIntentDetection {
                category: ToolIntentCategory::GenericToolIntent,
                confidence: 0.0,
                detected_language: detect_language(&self.registry, trimmed),
                signals: vec!["only_quoted_or_code_content".to_owned()],
                candidate_tools: Vec::new(),
                matched_excerpt: String::new(),
                suppressed: true,
                suppression_reason: Some(SuppressionReason::QuotedOrCodeOnly),
            });
        }

        // Focus primarily on the active concluding prose (tail lines), where small models
        // announce their next intended tool action before prematurely ending the turn.
        let tail_start = non_quoted_lines.len().saturating_sub(4);
        let focus_text = non_quoted_lines[tail_start..].join("\n");
        let focus_lower = focus_text.to_ascii_lowercase();
        let full_prose_lower = non_quoted_lines.join("\n").to_ascii_lowercase();
        let detected_language = detect_language(&self.registry, &full_prose_lower);

        // Also inspect individual concluding sentences so a past-completed first sentence
        // ("I finished reading models.py. Now I will inspect db_manager.py...") does not
        // mask a genuine imminent announcement in the final sentence.
        let sentences = split_sentences(&focus_text);
        let active_sentence = sentences
            .last()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(focus_text.trim());
        let active_lower = active_sentence.to_ascii_lowercase();

        // Check whether any sentence in the concluding window has a strong intent match.
        let candidate_spans: Vec<(&str, String)> = sentences
            .iter()
            .rev()
            .take(2)
            .map(|s| (*s, s.to_ascii_lowercase()))
            .collect();

        let mut best_match: Option<(ToolIntentCategory, f32, Vec<String>, String, &str)> = None;

        for (raw_span, span_lower) in &candidate_spans {
            let span_unquoted = strip_inline_quotes(span_lower);
            if span_unquoted.trim().is_empty() {
                continue;
            }
            // Check future-action markers across all registered packs to support mixed-language
            // utterances (e.g. Portuguese introducer + English tool phrase).
            let any_pack_future_marker = self.registry.packs().iter().any(|p| {
                p.future_action_markers
                    .iter()
                    .any(|m| contains_phrase(&span_unquoted, m))
            });
            for pack in self.registry.packs() {
                let has_future_marker = any_pack_future_marker;

                for rule in &pack.rules {
                    let prefix_hit = rule
                        .action_prefixes
                        .iter()
                        .find(|p| contains_phrase(&span_unquoted, p));
                    let phrase_hit = rule
                        .action_phrases
                        .iter()
                        .find(|p| contains_phrase(&span_unquoted, p));

                    if let Some(phrase) = phrase_hit {
                        let mut score = rule.weight;
                        let mut signals =
                            vec![format!("rule:{}", rule.id), format!("phrase:{phrase}")];
                        if let Some(pref) = prefix_hit {
                            score += self.scoring.future_action_bonus;
                            signals.push(format!("prefix:{pref}"));
                        } else if has_future_marker {
                            score += self.scoring.future_action_bonus * 0.85;
                            signals.push("future_action_marker".to_owned());
                        } else {
                            // Without future-action phrasing, penalize so bare nouns/explanations
                            // don't look like imminent tool announcements.
                            score *= 0.55;
                        }

                        if has_concrete_target_cue(raw_span, rule.category) {
                            score += self.scoring.target_identifier_bonus;
                            signals.push("concrete_target_cue".to_owned());
                        }

                        let trailing = raw_span.trim_end();
                        if trailing.ends_with("...")
                            || trailing.ends_with('…')
                            || trailing.ends_with(':')
                        {
                            score += self.scoring.trailing_ellipsis_or_colon_bonus;
                            signals.push("imminent_trailing_punctuation".to_owned());
                        }

                        let better = best_match
                            .as_ref()
                            .is_none_or(|(_, best_score, _, _, _)| score > *best_score);
                        if better {
                            best_match = Some((
                                rule.category,
                                score,
                                signals,
                                (*raw_span).to_owned(),
                                pack.language.as_str(),
                            ));
                        }
                    }
                }
            }
        }

        // Also check dynamic tool-name mentions paired with explicit future-action language
        // (covers custom MCP tools not listed in static packs).
        if best_match.is_none() {
            let active_unquoted = strip_inline_quotes(&active_lower);
            let has_future = self.registry.packs().iter().any(|p| {
                p.future_action_markers
                    .iter()
                    .any(|m| contains_phrase(&active_unquoted, m))
            });
            if has_future {
                for tool in ctx.available_tools {
                    let tool_name_lower = tool.name.to_ascii_lowercase();
                    let qual_lower = tool.qualified_name.to_ascii_lowercase();
                    if active_unquoted.contains(&tool_name_lower)
                        || active_unquoted.contains(&qual_lower)
                    {
                        let category = infer_tool_capabilities(tool)
                            .into_iter()
                            .next()
                            .unwrap_or(ToolIntentCategory::GenericToolIntent);
                        best_match = Some((
                            category,
                            0.62,
                            vec![
                                "future_action_marker".to_owned(),
                                format!("tool_mention:{}", tool.name),
                            ],
                            active_sentence.to_owned(),
                            detected_language.as_str(),
                        ));
                        break;
                    }
                }
            }
        }

        let (category, mut confidence, mut signals, excerpt, _matched_lang) = best_match?;

        // Run False Positive Prevention on the matched excerpt BEFORE boosting with context.
        if let Some(reason) =
            self.check_false_positive_suppression(&excerpt, &focus_lower, category)
        {
            return Some(ToolIntentDetection {
                category,
                confidence: 0.0,
                detected_language,
                signals,
                candidate_tools: Vec::new(),
                matched_excerpt: excerpt,
                suppressed: true,
                suppression_reason: Some(reason),
            });
        }

        // Context-aware signal reinforcement.
        let matching_tools = matching_tools_for_category(category, ctx.available_tools);
        if matching_tools.is_empty() && !ctx.available_tools.is_empty() {
            // Still record the detected intent, marked unavailable for downstream UnavailableTool handling.
            signals.push("no_registered_tool_for_category".to_owned());
        } else if !matching_tools.is_empty() {
            confidence += self.scoring.registered_tool_bonus;
            signals.push(format!("registered_tools:{}", matching_tools.len()));
        }

        if let Some(step) = ctx.pending_plan_step
            && plan_step_aligns_with_category(step, category)
        {
            confidence += self.scoring.pending_plan_step_bonus;
            signals.push(format!("pending_plan_step:{}", step.id));
        }

        if let Some(goal) = ctx.goal_contract
            && goal_aligns_with_category(goal, category)
        {
            confidence += 0.06;
            signals.push(format!("goal_contract:{}", goal.id));
        }

        if !ctx.prior_tool_names.is_empty() {
            confidence += self.scoring.prior_tool_momentum_bonus;
            signals.push("prior_tool_momentum".to_owned());
        }

        confidence = confidence.clamp(0.0, 1.0);
        let candidate_tools: Vec<String> = matching_tools
            .iter()
            .map(|t| t.qualified_name.clone())
            .collect();

        if confidence < self.scoring.min_confidence_threshold {
            return Some(ToolIntentDetection {
                category,
                confidence,
                detected_language,
                signals,
                candidate_tools,
                matched_excerpt: excerpt,
                suppressed: true,
                suppression_reason: Some(SuppressionReason::BelowConfidenceThreshold),
            });
        }

        Some(ToolIntentDetection {
            category,
            confidence,
            detected_language,
            signals,
            candidate_tools,
            matched_excerpt: excerpt,
            suppressed: false,
            suppression_reason: None,
        })
    }

    fn check_false_positive_suppression(
        &self,
        excerpt: &str,
        _focus_lower: &str,
        _category: ToolIntentCategory,
    ) -> Option<SuppressionReason> {
        let trimmed = excerpt.trim();
        let lower = trimmed.to_ascii_lowercase();
        let unquoted = strip_inline_quotes(&lower);

        // 1. Questions or asking the user whether an action should be performed.
        if trimmed.ends_with('?') {
            return Some(SuppressionReason::AskingUserPermissionOrQuestion);
        }
        for pack in self.registry.packs() {
            if pack
                .question_offer_markers
                .iter()
                .any(|m| contains_phrase(&unquoted, m))
            {
                return Some(SuppressionReason::AskingUserPermissionOrQuestion);
            }
        }

        // 2. Negations / explicit refusals or avoiding an action.
        for pack in self.registry.packs() {
            if pack
                .negation_markers
                .iter()
                .any(|m| contains_phrase(&unquoted, m))
            {
                return Some(SuppressionReason::NegatedOrDeclined);
            }
        }

        // 3. Hypothetical / conditional statements ("if we were to run...", "poderia pesquisar...").
        for pack in self.registry.packs() {
            if pack
                .hypothetical_markers
                .iter()
                .any(|m| contains_phrase(&unquoted, m))
            {
                return Some(SuppressionReason::HypotheticalOrConditional);
            }
        }

        // 4. Explanatory / meta-documentation about how tools work.
        for pack in self.registry.packs() {
            if pack
                .explanatory_markers
                .iter()
                .any(|m| contains_phrase(&unquoted, m))
            {
                return Some(SuppressionReason::ExplanatoryOrDocumentation);
            }
        }

        // 5. Already-completed past tense report with no future-action marker in the same clause.
        let has_future = self.registry.packs().iter().any(|p| {
            p.future_action_markers
                .iter()
                .any(|m| contains_phrase(&unquoted, m))
        });
        if !has_future {
            for pack in self.registry.packs() {
                if pack
                    .past_completed_markers
                    .iter()
                    .any(|m| contains_phrase(&unquoted, m))
                {
                    return Some(SuppressionReason::AlreadyCompletedReport);
                }
            }
        }

        None
    }
}

fn detect_language(registry: &IntentPatternRegistry, text_lower: &str) -> String {
    let mut best_lang = "en".to_owned();
    let mut best_hits = 0usize;
    for pack in registry.packs() {
        let hits = pack
            .language_markers
            .iter()
            .filter(|m| contains_phrase(text_lower, m))
            .count();
        if hits > best_hits {
            best_hits = hits;
            best_lang = pack.language.clone();
        }
    }
    best_lang
}

fn extract_unquoted_prose_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() || trimmed.starts_with('>') {
            continue;
        }
        // Skip lines that are purely wrapped in quotes ("..." or '...').
        if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
        {
            continue;
        }
        lines.push(trimmed);
    }
    lines
}

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let is_break = b == b'\n'
            || ((b == b'.' || b == b'!' || b == b'?')
                && bytes
                    .get(i + 1)
                    .is_none_or(|next| next.is_ascii_whitespace()));
        if is_break {
            // Keep trailing "..." intact as part of the sentence instead of splitting mid-ellipsis.
            if b == b'.' && bytes.get(i + 1) == Some(&b'.') {
                i += 1;
                continue;
            }
            let end = if b == b'\n' { i } else { i + 1 };
            let seg = text[start..end].trim();
            if !seg.is_empty() {
                out.push(seg);
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < text.len() {
        let seg = text[start..].trim();
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

fn strip_inline_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_double = false;
    for ch in text.chars() {
        if ch == '"' {
            in_double = !in_double;
            out.push(' ');
        } else if !in_double {
            out.push(ch);
        }
    }
    out
}

fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let mut search_start = 0usize;
    while let Some(idx) = haystack[search_start..].find(phrase) {
        let abs_start = search_start + idx;
        let abs_end = abs_start + phrase.len();
        let left_ok = abs_start == 0
            || haystack[..abs_start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = abs_end == haystack.len()
            || haystack[abs_end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        search_start = abs_start + phrase.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn has_concrete_target_cue(raw_span: &str, category: ToolIntentCategory) -> bool {
    let lower = raw_span.to_ascii_lowercase();
    let has_backtick_ref = raw_span.contains('`');
    let has_file_ext = [
        ".rs", ".py", ".ts", ".js", ".json", ".toml", ".yaml", ".yml", ".md", ".sql", ".csv",
        ".html", ".css", ".txt", ".pdf",
    ]
    .iter()
    .any(|ext| lower.contains(ext));
    let has_url = lower.contains("http://") || lower.contains("https://") || lower.contains("www.");

    match category {
        ToolIntentCategory::WebFetchIntent => has_url || has_backtick_ref,
        ToolIntentCategory::FileReadIntent
        | ToolIntentCategory::FileWriteIntent
        | ToolIntentCategory::CodeSearchIntent => {
            has_backtick_ref || has_file_ext || lower.contains('/')
        }
        ToolIntentCategory::TerminalExecutionIntent | ToolIntentCategory::GitOperationIntent => {
            has_backtick_ref
                || lower.contains("cargo ")
                || lower.contains("pytest")
                || lower.contains("npm ")
                || lower.contains("git ")
        }
        ToolIntentCategory::SqlQueryIntent => {
            has_backtick_ref || lower.contains("select ") || lower.contains("sql")
        }
        _ => has_backtick_ref || has_file_ext || has_url,
    }
}

fn plan_step_aligns_with_category(step: &PlanStepItem, category: ToolIntentCategory) -> bool {
    let text = format!(
        "{} {} {}",
        step.title.to_ascii_lowercase(),
        step.short_description.to_ascii_lowercase(),
        step.expected_actions.join(" ").to_ascii_lowercase()
    );
    match category {
        ToolIntentCategory::WebSearchIntent | ToolIntentCategory::WebFetchIntent => {
            text.contains("search")
                || text.contains("web")
                || text.contains("pesquis")
                || text.contains("fetch")
                || text.contains("docs")
        }
        ToolIntentCategory::FileReadIntent | ToolIntentCategory::CodeSearchIntent => {
            text.contains("read")
                || text.contains("inspect")
                || text.contains("list")
                || text.contains("search")
                || text.contains("ler")
                || text.contains("inspecion")
        }
        ToolIntentCategory::FileWriteIntent => {
            text.contains("edit")
                || text.contains("write")
                || text.contains("create")
                || text.contains("update")
                || text.contains("modify")
                || text.contains("criar")
                || text.contains("editar")
        }
        ToolIntentCategory::TerminalExecutionIntent => {
            text.contains("test")
                || text.contains("run")
                || text.contains("build")
                || text.contains("command")
                || text.contains("executar")
        }
        ToolIntentCategory::GitOperationIntent => text.contains("git") || text.contains("diff"),
        ToolIntentCategory::SqlQueryIntent => text.contains("sql") || text.contains("query"),
        ToolIntentCategory::DocumentProcessingIntent => {
            text.contains("document") || text.contains("pdf") || text.contains("extract")
        }
        ToolIntentCategory::DataAnalysisIntent => {
            text.contains("csv") || text.contains("data") || text.contains("analy")
        }
        ToolIntentCategory::GenericToolIntent => true,
    }
}

fn goal_aligns_with_category(goal: &GoalContract, category: ToolIntentCategory) -> bool {
    let obj = goal.objective.to_ascii_lowercase();
    match category {
        ToolIntentCategory::WebSearchIntent | ToolIntentCategory::WebFetchIntent => {
            goal.scope.allow_network || obj.contains("search") || obj.contains("pesquis")
        }
        ToolIntentCategory::TerminalExecutionIntent => {
            goal.scope.allow_shell_commands || obj.contains("test") || obj.contains("build")
        }
        ToolIntentCategory::FileWriteIntent => {
            goal.scope.allow_mutations || obj.contains("implement") || obj.contains("fix")
        }
        _ => true,
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn english_pack() -> IntentLanguagePack {
    let future_prefixes = s(&[
        "i'll",
        "i will",
        "let me",
        "i'm going to",
        "i am going to",
        "next, i'll",
        "next i will",
        "now i'll",
        "now i will",
        "starting with",
        "first, i'll",
        "first i will",
        "please wait while i",
        "hold on while i",
    ]);
    IntentLanguagePack {
        language: "en".to_owned(),
        language_markers: s(&[
            "i'll", "let me", "i will", "the", "files", "search", "tests", "command",
        ]),
        future_action_markers: future_prefixes.clone(),
        negation_markers: s(&[
            "will not",
            "won't",
            "do not need to",
            "don't need to",
            "not going to",
            "skip running",
            "avoid running",
            "cannot run",
            "can't run",
            "unable to",
            "no need to",
            "without running",
            "declined to",
        ]),
        hypothetical_markers: s(&[
            "if we were to",
            "if you want to",
            "if needed",
            "could run",
            "could search",
            "could inspect",
            "could read",
            "could execute",
            "would run",
            "would search",
            "would inspect",
            "might run",
            "hypothetically",
            "for example, you could",
            "in theory",
        ]),
        explanatory_markers: s(&[
            "this tool",
            "the tool lets you",
            "is used to",
            "works by",
            "you can use",
            "to use this",
            "for example",
            "here is how",
            "documentation says",
            "allows you to",
        ]),
        question_offer_markers: s(&[
            "would you like me to",
            "do you want me to",
            "should i",
            "shall i",
            "want me to",
            "may i",
        ]),
        past_completed_markers: s(&[
            "already ran",
            "already searched",
            "already read",
            "already inspected",
            "already listed",
            "already executed",
            "have read",
            "have searched",
            "have inspected",
            "have run",
            "i inspected",
            "i read",
            "i searched",
            "i ran",
            "completed running",
            "finished inspecting",
        ]),
        rules: vec![
            IntentPatternRule {
                id: "en_web_search".into(),
                language: "en".into(),
                category: ToolIntentCategory::WebSearchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "search the web",
                    "search online",
                    "search the internet",
                    "look up online",
                    "look that up",
                    "query the web",
                    "web search",
                    "search for up-to-date",
                    "search documentation online",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "en_web_fetch".into(),
                language: "en".into(),
                category: ToolIntentCategory::WebFetchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "fetch the page",
                    "fetch this url",
                    "fetch the documentation",
                    "download the page",
                    "open the url",
                    "retrieve the webpage",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "en_file_read".into(),
                language: "en".into(),
                category: ToolIntentCategory::FileReadIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "inspect the file",
                    "inspect the source files",
                    "inspect the project",
                    "let me inspect",
                    "let me read",
                    "let me check",
                    "read the file",
                    "read file",
                    "check the file",
                    "open the file",
                    "list the files",
                    "list the directory",
                    "list the contents",
                    "examine the file",
                    "starting with",
                ]),
                weight: 0.46,
            },
            IntentPatternRule {
                id: "en_file_write".into(),
                language: "en".into(),
                category: ToolIntentCategory::FileWriteIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "edit the file",
                    "update the file",
                    "modify the file",
                    "write the file",
                    "create the file",
                    "prepare the files",
                    "apply the patch",
                    "save the changes",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "en_code_search".into(),
                language: "en".into(),
                category: ToolIntentCategory::CodeSearchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "search the codebase",
                    "search the code",
                    "search for references",
                    "grep for",
                    "find the definition",
                    "find usages",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "en_terminal_exec".into(),
                language: "en".into(),
                category: ToolIntentCategory::TerminalExecutionIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "execute the tests",
                    "run the tests",
                    "run tests",
                    "run cargo",
                    "run pytest",
                    "run the command",
                    "execute the command",
                    "run the build",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "en_git_op".into(),
                language: "en".into(),
                category: ToolIntentCategory::GitOperationIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "check git status",
                    "run git diff",
                    "inspect git diff",
                    "check git log",
                    "create a git commit",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "en_sql_query".into(),
                language: "en".into(),
                category: ToolIntentCategory::SqlQueryIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "run the sql query",
                    "execute the sql",
                    "query the database",
                    "run a query on the database",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "en_doc_process".into(),
                language: "en".into(),
                category: ToolIntentCategory::DocumentProcessingIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "parse the pdf",
                    "extract text from the document",
                    "inspect the document",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "en_data_analysis".into(),
                language: "en".into(),
                category: ToolIntentCategory::DataAnalysisIntent,
                action_prefixes: future_prefixes,
                action_phrases: s(&[
                    "analyze the spreadsheet",
                    "inspect the csv",
                    "analyze the dataset",
                ]),
                weight: 0.48,
            },
        ],
    }
}

fn portuguese_pack() -> IntentLanguagePack {
    let future_prefixes = s(&[
        "vou",
        "agora vou",
        "primeiro vou",
        "deixe-me",
        "deixa eu",
        "irei",
        "vamos",
        "começando por",
        "comecando por",
        "em seguida vou",
        "aguarde um momento",
        "aguarde enquanto",
    ]);
    IntentLanguagePack {
        language: "pt".to_owned(),
        language_markers: s(&[
            "vou",
            "arquivos",
            "pesquisar",
            "inspecionar",
            "executar",
            "agora",
            "projeto",
            "consulta",
        ]),
        future_action_markers: future_prefixes.clone(),
        negation_markers: s(&[
            "não vou",
            "nao vou",
            "não preciso",
            "nao preciso",
            "não irei",
            "nao irei",
            "sem executar",
            "evitei",
            "não é necessário",
            "nao e necessario",
            "não consigo executar",
            "nao consigo executar",
        ]),
        hypothetical_markers: s(&[
            "poderia",
            "poderíamos",
            "se precisarmos",
            "se você quiser",
            "se voce quiser",
            "caso seja necessário",
            "caso seja necessario",
            "hipoteticamente",
            "em teoria",
            "seria possível",
            "seria possivel",
        ]),
        explanatory_markers: s(&[
            "essa ferramenta",
            "esta ferramenta",
            "serve para",
            "funciona assim",
            "por exemplo",
            "você pode usar",
            "voce pode usar",
            "permite que você",
            "permite que voce",
        ]),
        question_offer_markers: s(&[
            "quer que eu",
            "gostaria que eu",
            "posso executar",
            "devo executar",
            "deseja que eu",
        ]),
        past_completed_markers: s(&[
            "já pesquisei",
            "ja pesquisei",
            "já li",
            "ja li",
            "já inspecionei",
            "ja inspecionei",
            "já executei",
            "ja executei",
            "já listei",
            "ja listei",
            "foi executado",
            "concluí a leitura",
            "conclui a leitura",
        ]),
        rules: vec![
            IntentPatternRule {
                id: "pt_web_search".into(),
                language: "pt".into(),
                category: ToolIntentCategory::WebSearchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "pesquisar na internet",
                    "pesquisar isso na internet",
                    "pesquisar na web",
                    "buscar na internet",
                    "buscar na web",
                    "fazer uma busca na web",
                    "procurar online",
                    "pesquisar online",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "pt_web_fetch".into(),
                language: "pt".into(),
                category: ToolIntentCategory::WebFetchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "acessar a página",
                    "acessar a pagina",
                    "baixar a página",
                    "ler a página",
                    "buscar a url",
                    "extrair a página",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "pt_file_read".into(),
                language: "pt".into(),
                category: ToolIntentCategory::FileReadIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "inspecionar o",
                    "inspecionar os",
                    "vou inspecionar",
                    "vou ler",
                    "vou verificar",
                    "consultar os arquivos",
                    "consultar o arquivo",
                    "ler o arquivo",
                    "ler os arquivos",
                    "verificar o arquivo",
                    "listar o conteúdo",
                    "listar o conteudo",
                    "listar os arquivos",
                    "abrir o arquivo",
                    "começando por",
                    "comecando por",
                ]),
                weight: 0.46,
            },
            IntentPatternRule {
                id: "pt_file_write".into(),
                language: "pt".into(),
                category: ToolIntentCategory::FileWriteIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "editar o arquivo",
                    "alterar o arquivo",
                    "modificar o arquivo",
                    "criar o arquivo",
                    "criar os arquivos",
                    "preparo os arquivos",
                    "preparar os arquivos",
                    "escrever no arquivo",
                    "salvar o arquivo",
                    "aplicar a alteração",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "pt_code_search".into(),
                language: "pt".into(),
                category: ToolIntentCategory::CodeSearchIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "buscar no código",
                    "buscar no codigo",
                    "pesquisar no código",
                    "procurar referências",
                    "encontrar a definição",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "pt_terminal_exec".into(),
                language: "pt".into(),
                category: ToolIntentCategory::TerminalExecutionIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "executar os testes",
                    "rodar os testes",
                    "executar o comando",
                    "rodar o comando",
                    "rodar o build",
                    "executar cargo",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "pt_git_op".into(),
                language: "pt".into(),
                category: ToolIntentCategory::GitOperationIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "verificar o git status",
                    "ver o git diff",
                    "checar o histórico git",
                    "fazer commit",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "pt_sql_query".into(),
                language: "pt".into(),
                category: ToolIntentCategory::SqlQueryIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "executar a consulta sql",
                    "rodar a query sql",
                    "consultar o banco de dados",
                ]),
                weight: 0.50,
            },
            IntentPatternRule {
                id: "pt_doc_process".into(),
                language: "pt".into(),
                category: ToolIntentCategory::DocumentProcessingIntent,
                action_prefixes: future_prefixes.clone(),
                action_phrases: s(&[
                    "processar o pdf",
                    "extrair texto do documento",
                    "analisar o documento",
                ]),
                weight: 0.48,
            },
            IntentPatternRule {
                id: "pt_data_analysis".into(),
                language: "pt".into(),
                category: ToolIntentCategory::DataAnalysisIntent,
                action_prefixes: future_prefixes,
                action_phrases: s(&[
                    "analisar a planilha",
                    "inspecionar o csv",
                    "analisar os dados",
                ]),
                weight: 0.48,
            },
        ],
    }
}
