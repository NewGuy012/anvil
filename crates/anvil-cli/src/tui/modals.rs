use anvil_intent::{
    BUILTIN_AGENT_PRESET_NAMES, FindingCategory, FindingSeverity, RepoPolicy, Task, TaskMode,
    TaskTier, VerifyProfile, WorkerConfig,
};
use anvil_review::ReviewConfig;

use super::toggles::{HooksState, TogglesState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    Option,
}

/// Shared interface allowing multi-field TUI modals to share navigation and text-entry logic.
pub trait InteractiveForm {
    fn field_count(&self) -> usize;
    fn active_field(&self) -> usize;
    fn set_active_field(&mut self, idx: usize);
    fn field_kind(&self, idx: usize) -> FormFieldKind;
    fn active_text_mut(&mut self) -> Option<&mut String>;
    fn cycle_field(&mut self, idx: usize, forward: bool);
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewTaskForm {
    pub active: usize,
    pub title: String,
    pub tier_idx: usize,
    pub mode_idx: usize,
    pub owned_paths: String,
}

impl NewTaskForm {
    pub fn tier_label(&self) -> &'static str {
        match self.tier_idx {
            0 => "Auto (recommended)",
            1 => "Quick (small edit)",
            2 => "Standard (normal feature)",
            _ => "Architecture (high risk)",
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.mode_idx == 0 {
            "AI can edit files"
        } else {
            "Read-only (no edits)"
        }
    }
}

impl InteractiveForm for NewTaskForm {
    fn field_count(&self) -> usize {
        4
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 4;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        match idx {
            0 | 3 => FormFieldKind::Text,
            _ => FormFieldKind::Option,
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.active {
            0 => Some(&mut self.title),
            3 => Some(&mut self.owned_paths),
            _ => None,
        }
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            1 => self.tier_idx = cycle_index(self.tier_idx, 4, forward),
            2 => self.mode_idx = cycle_index(self.mode_idx, 2, forward),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTaskForm {
    pub active: usize,
    pub task_id: String,
    pub title: String,
    pub tier_idx: usize,
    pub mode_idx: usize,
    pub owned_paths: String,
}

impl EditTaskForm {
    pub fn from_task(task: &Task) -> Self {
        let tier_idx = match task.tier {
            TaskTier::Quick => 0,
            TaskTier::Standard => 1,
            TaskTier::Arch => 2,
        };
        let mode_idx = match task.mode {
            TaskMode::Implement => 0,
            TaskMode::ReadOnly => 1,
        };
        Self {
            active: 0,
            task_id: task.id.clone(),
            title: task.title.clone(),
            tier_idx,
            mode_idx,
            owned_paths: task.owned_paths.join(", "),
        }
    }

    pub fn selected_tier(&self) -> TaskTier {
        match self.tier_idx {
            0 => TaskTier::Quick,
            1 => TaskTier::Standard,
            _ => TaskTier::Arch,
        }
    }

    pub fn selected_mode(&self) -> TaskMode {
        if self.mode_idx == 0 {
            TaskMode::Implement
        } else {
            TaskMode::ReadOnly
        }
    }
}

impl InteractiveForm for EditTaskForm {
    fn field_count(&self) -> usize {
        4
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 4;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        match idx {
            0 | 3 => FormFieldKind::Text,
            _ => FormFieldKind::Option,
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.active {
            0 => Some(&mut self.title),
            3 => Some(&mut self.owned_paths),
            _ => None,
        }
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            1 => self.tier_idx = cycle_index(self.tier_idx, 3, forward),
            2 => self.mode_idx = cycle_index(self.mode_idx, 2, forward),
            _ => {}
        }
    }
}

const CLAIM_TTLS: [u64; 4] = [900, 1800, 3600, 7200];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimTaskForm {
    pub active: usize,
    pub task_id: Option<String>,
    pub sweep_only: bool,
    pub actor: String,
    pub ttl_idx: usize,
}

impl ClaimTaskForm {
    pub fn new(task_id: Option<String>) -> Self {
        let sweep_only = task_id.is_none();
        Self {
            active: 0,
            task_id,
            sweep_only,
            actor: "operator".to_string(),
            ttl_idx: 1,
        }
    }

    pub fn ttl_secs(&self) -> u64 {
        CLAIM_TTLS[self.ttl_idx % CLAIM_TTLS.len()]
    }
}

impl InteractiveForm for ClaimTaskForm {
    fn field_count(&self) -> usize {
        3
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 3;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        if idx == 1 {
            FormFieldKind::Text
        } else {
            FormFieldKind::Option
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        (self.active == 1).then_some(&mut self.actor)
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 if self.task_id.is_some() => self.sweep_only = !self.sweep_only,
            2 => self.ttl_idx = cycle_index(self.ttl_idx, CLAIM_TTLS.len(), forward),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxPackForm {
    pub active: usize,
    pub scopes: Vec<String>,
    pub scope_idx: usize,
    pub custom_scope: String,
    pub include_private: bool,
}

impl CtxPackForm {
    pub fn new(task: Option<&Task>, policy: Option<&RepoPolicy>) -> Self {
        let mut scopes = Vec::new();
        if let Some(t) = task
            && !t.owned_paths.is_empty()
        {
            scopes.push(format!("Task: {}", t.id));
        }
        if let Some(p) = policy {
            for key in p.features.keys() {
                scopes.push(format!("Feature: {key}"));
            }
        }
        scopes.push("All workspace".to_string());
        scopes.push("Custom globs".to_string());
        let custom_scope = task
            .filter(|t| !t.owned_paths.is_empty())
            .map(|t| t.owned_paths.join(", "))
            .unwrap_or_default();
        Self {
            active: 0,
            scopes,
            scope_idx: 0,
            custom_scope,
            include_private: false,
        }
    }

    pub fn scope_label(&self) -> &str {
        self.scopes
            .get(self.scope_idx)
            .map(String::as_str)
            .unwrap_or("All workspace")
    }
}

impl InteractiveForm for CtxPackForm {
    fn field_count(&self) -> usize {
        3
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 3;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        if idx == 1 {
            FormFieldKind::Text
        } else {
            FormFieldKind::Option
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        (self.active == 1).then_some(&mut self.custom_scope)
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 => self.scope_idx = cycle_index(self.scope_idx, self.scopes.len(), forward),
            2 => self.include_private = !self.include_private,
            _ => {}
        }
    }
}

const VERIFY_LANGS: [&str; 4] = ["auto", "rust", "python", "typescript"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOptionsForm {
    pub active: usize,
    pub profile: VerifyProfile,
    pub lang_idx: usize,
    pub scan_all_tests: bool,
    pub scan_all_policy: bool,
    pub update_baselines: bool,
    pub package: String,
}

impl Default for VerifyOptionsForm {
    fn default() -> Self {
        Self {
            active: 0,
            profile: VerifyProfile::Standard,
            lang_idx: 0,
            scan_all_tests: false,
            scan_all_policy: false,
            update_baselines: false,
            package: String::new(),
        }
    }
}

impl VerifyOptionsForm {
    pub fn lang_override(&self) -> Option<String> {
        let raw = VERIFY_LANGS[self.lang_idx % VERIFY_LANGS.len()];
        (raw != "auto").then(|| raw.to_string())
    }

    pub fn lang_label(&self) -> &'static str {
        VERIFY_LANGS[self.lang_idx % VERIFY_LANGS.len()]
    }

    pub fn cycle_profile(&mut self, forward: bool) {
        let idx = match self.profile {
            VerifyProfile::Quick => 0,
            VerifyProfile::Standard => 1,
            VerifyProfile::Release => 2,
        };
        let next = cycle_index(idx, 3, forward);
        self.profile = match next {
            0 => VerifyProfile::Quick,
            1 => VerifyProfile::Standard,
            _ => VerifyProfile::Release,
        };
    }
}

impl InteractiveForm for VerifyOptionsForm {
    fn field_count(&self) -> usize {
        6
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 6;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        if idx == 5 {
            FormFieldKind::Text
        } else {
            FormFieldKind::Option
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        (self.active == 5).then_some(&mut self.package)
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 => self.cycle_profile(forward),
            1 => self.lang_idx = cycle_index(self.lang_idx, VERIFY_LANGS.len(), forward),
            2 => self.scan_all_tests = !self.scan_all_tests,
            3 => self.scan_all_policy = !self.scan_all_policy,
            4 => self.update_baselines = !self.update_baselines,
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewRunnerChoice {
    ConfiguredPanel,
    QueueAndPack,
    Preset(String),
}

impl ReviewRunnerChoice {
    pub fn label(&self) -> String {
        match self {
            ReviewRunnerChoice::ConfiguredPanel => {
                "Configured panel_agents (.anvil/worker.json)".to_string()
            }
            ReviewRunnerChoice::QueueAndPack => "Queue + Pack Prompt (Antigravity)".to_string(),
            ReviewRunnerChoice::Preset(name) => format!("CLI runner: {name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReviewForm {
    pub active: usize,
    pub runners: Vec<ReviewRunnerChoice>,
    pub runner_idx: usize,
    pub include_workdir: bool,
    pub review_types: Vec<String>,
    pub review_type_idx: usize,
}

impl RunReviewForm {
    pub fn new(worker: &WorkerConfig, review_cfg: &ReviewConfig) -> Self {
        let mut runners = Vec::new();
        if !worker.panel_agents.is_empty() {
            runners.push(ReviewRunnerChoice::ConfiguredPanel);
        }
        runners.push(ReviewRunnerChoice::QueueAndPack);
        for preset in BUILTIN_AGENT_PRESET_NAMES {
            runners.push(ReviewRunnerChoice::Preset((*preset).to_string()));
        }

        let mut review_types = vec![
            "standard".to_string(),
            "security".to_string(),
            "design".to_string(),
            "tests".to_string(),
            "exhaustive".to_string(),
            "panel".to_string(),
        ];
        for custom in review_cfg.custom_types.keys() {
            if !review_types.contains(custom) {
                review_types.push(custom.clone());
            }
        }
        Self {
            active: 0,
            runners,
            runner_idx: 0,
            include_workdir: true,
            review_types,
            review_type_idx: 0,
        }
    }

    pub fn runner(&self) -> &ReviewRunnerChoice {
        &self.runners[self.runner_idx % self.runners.len()]
    }

    pub fn review_type(&self) -> &str {
        self.review_types
            .get(self.review_type_idx)
            .map(String::as_str)
            .unwrap_or("standard")
    }
}

impl InteractiveForm for RunReviewForm {
    fn field_count(&self) -> usize {
        3
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 3;
    }
    fn field_kind(&self, _idx: usize) -> FormFieldKind {
        FormFieldKind::Option
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        None
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 => self.runner_idx = cycle_index(self.runner_idx, self.runners.len(), forward),
            1 => self.include_workdir = !self.include_workdir,
            2 => {
                self.review_type_idx =
                    cycle_index(self.review_type_idx, self.review_types.len(), forward);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefineForm {
    pub active: usize,
    pub task_id: String,
    pub max_iters: usize,
    pub backends: Vec<String>,
    pub backend_idx: usize,
    pub fixer_cmd: String,
}

impl RefineForm {
    pub fn new(task_id: String, worker: &WorkerConfig) -> Self {
        let mut backends = Vec::new();
        if !worker.panel_agents.is_empty() {
            backends.push("configured".to_string());
        }
        for preset in BUILTIN_AGENT_PRESET_NAMES {
            backends.push((*preset).to_string());
        }
        Self {
            active: 2,
            task_id,
            max_iters: 3,
            backends,
            backend_idx: 0,
            fixer_cmd: String::new(),
        }
    }

    pub fn backend_label(&self) -> &str {
        self.backends
            .get(self.backend_idx)
            .map(String::as_str)
            .unwrap_or("claude")
    }

    pub fn backend_override(&self) -> Option<String> {
        let label = self.backend_label();
        (label != "configured").then(|| label.to_string())
    }
}

impl InteractiveForm for RefineForm {
    fn field_count(&self) -> usize {
        3
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 3;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        if idx == 2 {
            FormFieldKind::Text
        } else {
            FormFieldKind::Option
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        (self.active == 2).then_some(&mut self.fixer_cmd)
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 => {
                self.max_iters = if forward {
                    (self.max_iters % 10) + 1
                } else if self.max_iters <= 1 {
                    10
                } else {
                    self.max_iters - 1
                };
            }
            1 => self.backend_idx = cycle_index(self.backend_idx, self.backends.len(), forward),
            _ => {}
        }
    }
}

const FINDING_SEVERITIES: [FindingSeverity; 5] = [
    FindingSeverity::Low,
    FindingSeverity::Medium,
    FindingSeverity::High,
    FindingSeverity::Critical,
    FindingSeverity::Info,
];

const FINDING_CATEGORIES: [FindingCategory; 8] = [
    FindingCategory::Bug,
    FindingCategory::Security,
    FindingCategory::Concurrency,
    FindingCategory::ErrorHandling,
    FindingCategory::Performance,
    FindingCategory::TestGap,
    FindingCategory::Design,
    FindingCategory::Nitpick,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFindingForm {
    pub active: usize,
    pub severity_idx: usize,
    pub category_idx: usize,
    pub file: String,
    pub line: String,
    pub title: String,
    pub mechanism: String,
    pub patch: String,
}

impl Default for OpenFindingForm {
    fn default() -> Self {
        Self {
            active: 2,
            severity_idx: 1,
            category_idx: 0,
            file: String::new(),
            line: String::new(),
            title: String::new(),
            mechanism: String::new(),
            patch: String::new(),
        }
    }
}

impl OpenFindingForm {
    pub fn severity(&self) -> FindingSeverity {
        FINDING_SEVERITIES[self.severity_idx % FINDING_SEVERITIES.len()]
    }

    pub fn category(&self) -> FindingCategory {
        FINDING_CATEGORIES[self.category_idx % FINDING_CATEGORIES.len()]
    }
}

impl InteractiveForm for OpenFindingForm {
    fn field_count(&self) -> usize {
        7
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 7;
    }
    fn field_kind(&self, idx: usize) -> FormFieldKind {
        match idx {
            0 | 1 => FormFieldKind::Option,
            _ => FormFieldKind::Text,
        }
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.active {
            2 => Some(&mut self.file),
            3 => Some(&mut self.line),
            4 => Some(&mut self.title),
            5 => Some(&mut self.mechanism),
            6 => Some(&mut self.patch),
            _ => None,
        }
    }
    fn cycle_field(&mut self, idx: usize, forward: bool) {
        match idx {
            0 => {
                self.severity_idx =
                    cycle_index(self.severity_idx, FINDING_SEVERITIES.len(), forward);
            }
            1 => {
                self.category_idx =
                    cycle_index(self.category_idx, FINDING_CATEGORIES.len(), forward);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddLearningForm {
    pub active: usize,
    pub path_glob: String,
    pub pattern: String,
    pub rationale: String,
}

impl Default for AddLearningForm {
    fn default() -> Self {
        Self {
            active: 1,
            path_glob: "**/*".to_string(),
            pattern: String::new(),
            rationale: String::new(),
        }
    }
}

impl InteractiveForm for AddLearningForm {
    fn field_count(&self) -> usize {
        3
    }
    fn active_field(&self) -> usize {
        self.active
    }
    fn set_active_field(&mut self, idx: usize) {
        self.active = idx % 3;
    }
    fn field_kind(&self, _idx: usize) -> FormFieldKind {
        FormFieldKind::Text
    }
    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.active {
            0 => Some(&mut self.path_glob),
            1 => Some(&mut self.pattern),
            2 => Some(&mut self.rationale),
            _ => None,
        }
    }
    fn cycle_field(&mut self, _idx: usize, _forward: bool) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPreviewModal {
    pub title: String,
    pub subtitle: String,
    pub saved_path: Option<String>,
    pub content: String,
    pub scroll: u16,
}

/// Active modal dialog overlay, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    None,
    Help,
    ConfirmCloseWorktree { task_id: String },
    ConfirmPrune { items: Vec<String> },
    NewTask(NewTaskForm),
    EditTask(EditTaskForm),
    ClaimTask(ClaimTaskForm),
    CtxPack(CtxPackForm),
    VerifyOptions(VerifyOptionsForm),
    RunReview(RunReviewForm),
    Refine(RefineForm),
    OpenFinding(OpenFindingForm),
    AddLearning(AddLearningForm),
    Hooks(HooksState),
    Toggles(TogglesState),
    PromptPreview(PromptPreviewModal),
    FindingComment { finding_id: String, body: String },
    RequestChanges { task_id: String, note: String },
}

pub fn cycle_index(current: usize, len: usize, forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}
