use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, PromptTemplateId, PromptTemplateRecord, SkillRecord, SkillReferenceCategory,
    SkillReferenceFile, SkillScope,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, SkillsViewTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m9-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m9-ui-test/settings.toml"),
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
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1240.0, 820.0),
            )),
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
fn m9_ui_skills_view_templates_modal_and_composer_settle_zero_idle_repaints() {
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
    state.apply_control_event(ControlEvent::SkillsUpdated(vec![SkillRecord {
        id: SkillRecord::scoped_id(&SkillScope::Global, "rust-audit"),
        slug: "rust-audit".into(),
        name: "Rust Audit".into(),
        description: "Review Rust safety & clippy.".into(),
        scope: SkillScope::Global,
        source_dir: "/tmp/skills/rust-audit".into(),
        body: "Verify unsafe_code=forbid.".into(),
        tags: vec!["rust".into()],
        references: vec![SkillReferenceFile {
            rel_path: "references/checklist.md".into(),
            category: SkillReferenceCategory::References,
            size_bytes: 120,
        }],
        enabled: true,
        updated_at: 10,
    }]));
    state.apply_control_event(ControlEvent::PromptTemplatesUpdated(vec![
        PromptTemplateRecord {
            id: PromptTemplateId::new("tpl-review"),
            name: "Code Review".into(),
            description: "Structured code review".into(),
            category: "Coding".into(),
            body: "Review {{file}} focusing on {{focus|safety}}.".into(),
            variables: vec!["file".into(), "focus".into()],
            skill_slug: Some("rust-audit".into()),
            assistant_id: None,
            created_at: 10,
            updated_at: 10,
        },
    ]));

    // 1. Skills view renders with AccessKit 'New Skill' + draft submission emits SaveSkill.
    let mut open_cmds = Vec::new();
    state.open_skills(&mut open_cmds);
    assert!(matches!(
        open_cmds.as_slice(),
        [AppCommand::ReloadSkills { project_id: None }]
    ));

    state.begin_new_skill();
    if let Some(d) = state.skill_draft.as_mut() {
        d.slug = "sql-guard".into();
        d.name = "SQL Guard".into();
        d.description = "Validate SQL queries".into();
        d.tags_csv = "sql, sqlite".into();
        d.body = "Always run EXPLAIN before executing SQL.".into();
    }
    let mut save_cmds = Vec::new();
    state.submit_skill_draft(&mut save_cmds);
    assert!(matches!(
        save_cmds.as_slice(),
        [AppCommand::SaveSkill(req)] if req.slug == "sql-guard"
    ));

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_skills, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_new_skill_btn = out_skills
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| u.nodes.iter().any(|(_, n)| n.label() == Some("New Skill")));
    assert!(has_new_skill_btn, "expected AccessKit label 'New Skill'");
    assert!(
        !ctx.has_requested_repaint(),
        "Skills view must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    // 2. Templates tab + Template variable-fill modal -> inserts rendered prompt + @skill into Home composer.
    state.skills_view_tab = SkillsViewTab::Templates;
    state.open_apply_template(PromptTemplateId::new("tpl-review"));
    assert!(state.template_apply_modal.is_some());
    if let Some(m) = state.template_apply_modal.as_mut() {
        m.values.insert("file".into(), "structured.rs".into());
    }
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(
        !ctx.has_requested_repaint(),
        "Template apply modal must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    state.confirm_apply_template_modal();
    assert_eq!(state.active_view, ActiveView::Home);
    assert!(state.active_chat.focus_composer_requested);
    assert_eq!(
        state.active_chat.composer_text,
        "@rust-audit Review structured.rs focusing on safety."
    );
    // Clear focus request before checking zero idle repaints (focused TextEdit schedules cursor blink).
    state.active_chat.focus_composer_requested = false;

    // 3. Home composer in Advanced Mode exposes '@Skill' and 'Templates' AccessKit controls with 0 idle repaints.
    state.settings.advanced_mode = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_home, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_skill_btn = out_home
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Insert skill mention"))
        });
    assert!(
        has_skill_btn,
        "expected AccessKit label 'Insert skill mention' in chat composer"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "Home view with M9 composer buttons must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn builtin_skills_hidden_in_simple_mode_and_readonly_in_advanced_mode() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (builtins, _) = kestrel_core::builtin_skills::load_builtin_harness_skills();
    state.apply_control_event(ControlEvent::SkillsUpdated(builtins));
    state.active_view = ActiveView::Skills;

    // Simple Mode: built-ins must stay hidden.
    state.settings.advanced_mode = false;
    let (simple_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let simple_labels: Vec<String> = simple_out
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .filter_map(|(_, n)| n.label().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !simple_labels.iter().any(|l| l.contains("xlsx-csv-sqlite")),
        "built-in skills must stay hidden in Simple Mode"
    );

    // Advanced Mode: built-ins appear with disabled Edit/Delete buttons and zero idle repaints.
    state.settings.advanced_mode = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (adv_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let update = adv_out
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("accesskit update");
    let edit_node = update
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("Edit skill xlsx-csv-sqlite"))
        .map(|(_, n)| n)
        .expect("built-in Edit button present in Advanced Mode");
    assert!(edit_node.is_disabled(), "built-in Edit must be disabled");
    let del_node = update
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("Delete skill xlsx-csv-sqlite"))
        .map(|(_, n)| n)
        .expect("built-in Delete button present in Advanced Mode");
    assert!(del_node.is_disabled(), "built-in Delete must be disabled");
    assert!(
        !ctx.has_requested_repaint(),
        "Advanced Skills view must settle with zero idle repaints"
    );
}
