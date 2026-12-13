use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{AppSettings, StagedEdit, StagedEditId, StagedEditStatus};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m10-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m10-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
) -> (egui::FullOutput, Vec<AppCommand>) {
    run_frame_at(ctx, state, info, cache, ime, Vec2::new(1240.0, 820.0))
}

fn run_frame_at(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
) -> (egui::FullOutput, Vec<AppCommand>) {
    run_frame_at_with_events(ctx, state, info, cache, ime, size, Vec::new())
}

fn run_frame_at_with_events(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
}

#[test]
fn m10_ui_staged_diff_actions_remain_accessible_in_compact_window() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let edit_id = StagedEditId::new("compact-edit");
    state.apply_control_event(ControlEvent::StagedEditsUpdated(vec![StagedEdit {
        id: edit_id,
        project_id: None,
        conversation_id: None,
        rel_path: "src/compact.rs".into(),
        description: "Update compact diff UI".into(),
        original_sha256: None,
        original_content: String::new(),
        proposed_content: "fn compact() {}\n".into(),
        unified_diff: "--- /dev/null\n+++ b/src/compact.rs\n@@ -0,0 +1 @@\n+fn compact() {}\n"
            .into(),
        status: StagedEditStatus::Pending,
        created_at: 100,
    }]));
    state.staged_diffs_modal_open = true;

    for _ in 0..4 {
        let _ = run_frame_at(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            Vec2::new(320.0, 240.0),
        );
    }
    let (out, _) = run_frame_at(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(320.0, 240.0),
    );
    let labels = out
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|update| {
            update
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        labels
            .iter()
            .any(|label| label == "Apply staged edit src/compact.rs")
    );
    assert!(
        labels
            .iter()
            .any(|label| label == "Reject staged edit src/compact.rs")
    );
}

#[test]
fn m10_ui_staged_diff_review_modal_exposes_accesskit_actions_and_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });

    let edit_id = StagedEditId::new("edit-1");
    state.apply_control_event(ControlEvent::StagedEditsUpdated(vec![StagedEdit {
        id: edit_id.clone(),
        project_id: None,
        conversation_id: None,
        rel_path: "src/math.rs".into(),
        description: "Fix off-by-one bug in add()".into(),
        original_sha256: Some("abc".into()),
        original_content: "pub fn add(a: i32, b: i32) -> i32 { a - b }\n".into(),
        proposed_content: "pub fn add(a: i32, b: i32) -> i32 { a + b }\n".into(),
        unified_diff: "--- a/src/math.rs\n+++ b/src/math.rs\n@@ -1,1 +1,1 @@\n-pub fn add(a: i32, b: i32) -> i32 { a - b }\n+pub fn add(a: i32, b: i32) -> i32 { a + b }\n".into(),
        status: StagedEditStatus::Pending,
        created_at: 100,
    }, StagedEdit {
        id: StagedEditId::new("edit-2"),
        project_id: None,
        conversation_id: None,
        rel_path: "README.md".into(),
        description: "Document the change".into(),
        original_sha256: None,
        original_content: String::new(),
        proposed_content: "# New project notes\n".into(),
        unified_diff: "--- /dev/null\n+++ b/README.md\n@@ -0,0 +1,1 @@\n+# New project notes\n".into(),
        status: StagedEditStatus::Pending,
        created_at: 101,
    }]));
    assert_eq!(state.pending_staged_edit_count(), 2);

    // 1. Composer shows 'Review staged diffs' AccessKit button.
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_home, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_diff_btn = out_home
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Review staged diffs"))
        });
    assert!(
        has_diff_btn,
        "expected AccessKit label 'Review staged diffs'"
    );

    // 2. Opening Staged Code Diffs modal exposes Accept & Apply / Reject and settles with 0 idle repaints.
    state.staged_diffs_modal_open = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_modal, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_apply_btn = out_modal
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Apply staged edit src/math.rs"))
        });
    assert!(
        has_apply_btn,
        "expected AccessKit label 'Apply staged edit src/math.rs'"
    );
    let modal_labels: Vec<String> = out_modal
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|update| {
            update
                .nodes
                .iter()
                .flat_map(|(_, node)| {
                    node.label()
                        .into_iter()
                        .chain(node.value())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        modal_labels
            .iter()
            .any(|label| label == "Select file src/math.rs")
    );
    assert!(
        modal_labels
            .iter()
            .any(|label| label == "Select file README.md")
    );
    assert!(
        modal_labels.iter().any(|label| label == "Unified")
            && modal_labels.iter().any(|label| label == "Side by side"),
        "expected Unified / Side by side diff mode tabs: {modal_labels:?}"
    );
    let math_painted: Vec<&str> = out_modal
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        math_painted.contains(&"pub fn add(a: i32, b: i32) -> i32 { a + b }")
            && math_painted.contains(&"+"),
        "expected fastframe-ui-diff added line and '+' marker for src/math.rs: {math_painted:?}"
    );
    assert!(
        !math_painted.contains(&"# New project notes"),
        "unselected README diff must not be rendered alongside src/math.rs"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "Staged diffs modal must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    let second_file_label = out_modal
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.job.text == "README.md" => {
                Some(text.pos + text.galley.rect.size() * 0.5)
            }
            _ => None,
        })
        .expect("README.md file-navigation label is painted");
    let click = vec![
        egui::Event::PointerMoved(second_file_label),
        egui::Event::PointerButton {
            pos: second_file_label,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos: second_file_label,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
    ];
    let _ = run_frame_at_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1240.0, 820.0),
        click,
    );
    assert_eq!(
        state.staged_diff_selected_edit,
        Some(StagedEditId::new("edit-2"))
    );
    let (out_readme, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let painted_text: Vec<&str> = out_readme
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        painted_text.contains(&"# New project notes") && painted_text.contains(&"+"),
        "selected README diff was not rendered via fastframe-ui-diff: {painted_text:?}"
    );
    assert!(!painted_text.contains(&"pub fn add(a: i32, b: i32) -> i32 { a + b }"));

    // 3. Pure state helpers emit ApplyStagedEdit / RejectStagedEdit commands without I/O.
    let mut cmds = Vec::new();
    state.apply_staged_edit(edit_id.clone(), &mut cmds);
    state.reject_staged_edit(edit_id.clone(), &mut cmds);
    assert!(matches!(
        cmds.as_slice(),
        [
            AppCommand::ApplyStagedEdit { edit_id: a },
            AppCommand::RejectStagedEdit { edit_id: r }
        ] if a == &edit_id && r == &edit_id
    ));
}
