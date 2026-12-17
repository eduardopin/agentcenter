//! Training view: the SFT/LoRA runs an operator watches, their GPU/VRAM telemetry, the
//! loss and gradient-norm sparklines, the deterministic findings and the guarded advisory.
//!
//! The page never collects: [`TrainingPage::apply`] renders an already assembled
//! [`TrainingReport`], and [`TrainingPage::refresh`] loads the report named by
//! `AGENTCENTER_TRAINING_JSON` (inline JSON or a path) when the view opens, so the GTK main
//! thread never scans `/proc` and an idle Overview keeps its cost. Rendering is guarded by the
//! report itself: an equal report rebuilds nothing and paints nothing.
//!
//! The sparkline is [`crate::graph::Strip`], the detail history's own widget, at its own diff
//! guard: no timer, no animation, no repaint while the values hold still.

use crate::graph;
use adw::prelude::*;
use agentcenter_core::training::{
    AdvisorySource, GpuMetrics, LoraConfig, Severity, StepMetric, TrainingAdvisory, TrainingMethod,
    TrainingReport, TrainingRun, TrainingRunReport,
};
use std::cell::RefCell;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Report file read by [`TrainingPage::refresh`]: inline JSON, or a path to a file holding it.
pub const REPORT_ENV: &str = "AGENTCENTER_TRAINING_JSON";

/// Teto de leitura do arquivo de relatorio: 4 MiB, o mesmo dos metadados de uma execucao.
pub const MAX_REPORT_BYTES: u64 = 4 * 1024 * 1024;

const STACK_EMPTY: &str = "empty";
const STACK_REPORT: &str = "report";

/// A pagina Training inteira. Um `apply` igual nao mexe em widget nenhum.
pub struct TrainingPage {
    pub widget: gtk::Stack,
    #[cfg_attr(not(test), expect(dead_code, reason = "kept alive; read by tests"))]
    empty: adw::StatusPage,
    body: gtk::Box,
    last: RefCell<Option<TrainingReport>>,
}

impl TrainingPage {
    pub fn new() -> Self {
        let empty = adw::StatusPage::builder()
            .icon_name("applications-science-symbolic")
            .title("No Training Runs")
            .description(
                "No SFT/LoRA run and no GPU is visible right now. AgentCenter reads a \
                 training report when you open this view.",
            )
            .build();
        empty.add_css_class("training-empty");

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.add_css_class("training-body");
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        body.set_margin_start(12);
        body.set_margin_end(12);
        let clamp = adw::Clamp::builder().maximum_size(720).child(&body).build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&clamp)
            .build();

        let stack = gtk::Stack::new();
        stack.add_css_class("training-page");
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.set_vexpand(true);
        stack.add_named(&empty, Some(STACK_EMPTY));
        stack.add_named(&scroll, Some(STACK_REPORT));
        stack.set_visible_child_name(STACK_EMPTY);

        Self {
            widget: stack,
            empty,
            body,
            last: RefCell::new(None),
        }
    }

    /// Renders `report`; false when it is the report already on screen.
    pub fn apply(&self, report: &TrainingReport) -> bool {
        if self.last.borrow().as_ref() == Some(report) {
            return false;
        }
        self.last.replace(Some(report.clone()));
        self.render(report);
        true
    }

    /// Loads [`REPORT_ENV`] and applies it. Called when the view becomes visible, never per
    /// frame: no report means the empty state, and repeating the call is a no-op.
    pub fn refresh(&self) -> bool {
        let report = report_from_env().unwrap_or_default();
        self.apply(&report)
    }

    fn render(&self, report: &TrainingReport) {
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        if report.is_empty() {
            self.widget.set_visible_child_name(STACK_EMPTY);
            return;
        }
        self.widget.set_visible_child_name(STACK_REPORT);
        let gpus = report.gpu_telemetry();
        if !gpus.is_empty() {
            self.body.append(&gpu_section(&gpus));
        }
        if report.runs.is_empty() {
            let note = wrapping_label(
                "No SFT/LoRA training run is visible right now; the GPUs above are live.",
                &["training-empty-note"],
            );
            self.body.append(&note);
            return;
        }
        self.body.append(&runs_section(&report.runs));
    }

    /// Visible state of the empty page, for the window and the tests.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by tests"))]
    pub fn shows_empty_state(&self) -> bool {
        self.widget.visible_child_name().as_deref() == Some(STACK_EMPTY)
    }

    /// The empty page itself: `is_mapped` once the view is on screen.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by tests"))]
    pub fn empty_page(&self) -> &adw::StatusPage {
        &self.empty
    }
}

impl Default for TrainingPage {
    fn default() -> Self {
        Self::new()
    }
}

/// O relatorio de [`REPORT_ENV`]: JSON embutido na variavel, ou o caminho de um arquivo.
pub fn report_from_env() -> Option<TrainingReport> {
    let raw = std::env::var(REPORT_ENV).ok()?;
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let content = if text.starts_with('{') {
        text.to_string()
    } else {
        read_bounded(Path::new(text))?
    };
    serde_json::from_str(&content).ok()
}

fn read_bounded(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buffer = Vec::new();
    file.take(MAX_REPORT_BYTES + 1)
        .read_to_end(&mut buffer)
        .ok()?;
    if buffer.len() as u64 > MAX_REPORT_BYTES {
        return None;
    }
    String::from_utf8(buffer).ok()
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder().label(text).xalign(0.0).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn wrapping_label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

fn badge(text: &str, classes: &[&str]) -> gtk::Label {
    let mut all = vec!["training-badge"];
    all.extend_from_slice(classes);
    label(text, &all)
}

fn heading(text: &str) -> gtk::Label {
    label(text, &["training-heading"])
}

fn vram_fraction(gpu: &GpuMetrics) -> f64 {
    if gpu.vram_total_bytes == 0 {
        return 0.0;
    }
    (gpu.vram_used_bytes as f64 / gpu.vram_total_bytes as f64).clamp(0.0, 1.0)
}

fn vram_text(gpu: &GpuMetrics) -> String {
    format!(
        "{:.1} / {:.1} GiB · {:.0} %",
        gpu.vram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        gpu.vram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        vram_fraction(gpu) * 100.0
    )
}

fn gpu_title(gpu: &GpuMetrics) -> String {
    let name = gpu.name.trim();
    if name.is_empty() {
        format!("GPU {}", gpu.index)
    } else {
        format!("GPU {} · {name}", gpu.index)
    }
}

/// Utilizacao, temperatura e potencia, cada uma so quando a sonda a informou.
fn gpu_facts(gpu: &GpuMetrics) -> String {
    let mut facts = Vec::new();
    if let Some(util) = gpu.utilization_pct
        && util.is_finite()
    {
        facts.push(format!("{util:.0} % util"));
    }
    if let Some(temperature) = gpu.temperature_c {
        facts.push(format!("{temperature} °C"));
    }
    if let Some(power) = gpu.power_watts
        && power.is_finite()
    {
        facts.push(format!("{power:.0} W"));
    }
    facts.join(" · ")
}

fn gpu_section(gpus: &[&GpuMetrics]) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
    section.append(&heading("GPU / VRAM"));
    for gpu in gpus {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("training-card");
        card.append(&label(&gpu_title(gpu), &["training-title"]));
        let bar = gtk::ProgressBar::new();
        bar.add_css_class("training-vram");
        bar.set_show_text(true);
        bar.set_fraction(vram_fraction(gpu));
        bar.set_text(Some(&vram_text(gpu)));
        if vram_fraction(gpu) * 100.0 >= agentcenter_core::training::VRAM_CRITICAL_PCT {
            bar.add_css_class("vram-critical");
        } else if vram_fraction(gpu) * 100.0 >= agentcenter_core::training::VRAM_HIGH_PCT {
            bar.add_css_class("vram-high");
        }
        bar.set_tooltip_text(Some(&format!("{} VRAM {}", gpu_title(gpu), vram_text(gpu))));
        card.append(&bar);
        let facts = gpu_facts(gpu);
        if !facts.is_empty() {
            card.append(&wrapping_label(&facts, &["training-meta", "numeric"]));
        }
        section.append(&card);
    }
    section
}

fn runs_section(runs: &[TrainingRunReport]) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let title = match runs.len() {
        1 => "1 active run".to_string(),
        n => format!("{n} active runs"),
    };
    section.append(&heading(&title));
    for entry in runs {
        section.append(&run_card(entry));
    }
    section
}

fn run_card(entry: &TrainingRunReport) -> gtk::Box {
    let run = &entry.run;
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.add_css_class("training-card");
    let mut head = vec![run.framework.label(), run.method.label().to_string()];
    if run.pid != 0 {
        head.push(format!("pid {}", run.pid));
    }
    card.append(&badge_row(&head));
    card.append(&wrapping_label(
        &run_status(run),
        &["training-meta", "numeric"],
    ));
    let badges = lora_badges(run);
    if !badges.is_empty() {
        card.append(&badge_row(&badges));
    }
    let metrics = metrics_line(run);
    if !metrics.is_empty() {
        card.append(&wrapping_label(&metrics, &["training-meta", "numeric"]));
    }
    let sparks = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for (title, values) in [
        ("Loss", series(&run.history, |point| point.loss)),
        ("Grad norm", series(&run.history, |point| point.grad_norm)),
    ] {
        if let Some(cell) = spark_cell(title, &values) {
            sparks.append(&cell);
        }
    }
    if sparks.first_child().is_some() {
        card.append(&sparks);
    }
    for finding in &entry.findings {
        card.append(&finding_row(finding));
    }
    if let Some(advisory) = &entry.advisory {
        card.append(&advisory_box(advisory));
    }
    card
}

fn badge_row(badges: &[String]) -> adw::WrapBox {
    let row = adw::WrapBox::builder()
        .child_spacing(6)
        .line_spacing(4)
        .build();
    for text in badges {
        row.append(&badge(text, &["numeric"]));
    }
    row
}

fn format_number(value: f64) -> String {
    if value.abs() >= 1000.0 || (value != 0.0 && value.abs() < 0.0001) {
        return format!("{value:.2e}");
    }
    format!("{value:.4}")
}

/// O que a execucao esta fazendo agora: passo, epoca e ha quanto tempo nao anda.
fn run_status(run: &TrainingRun) -> String {
    let mut parts = Vec::new();
    parts.push(match run.max_steps {
        Some(max) if max > 0 => format!("step {} / {max}", run.global_step),
        _ => format!("step {}", run.global_step),
    });
    if let Some(epoch) = run.epoch
        && epoch.is_finite()
    {
        parts.push(format!("epoch {epoch:.2}"));
    }
    if let Some(seconds) = run.seconds_since_last_step {
        if seconds >= agentcenter_core::training::STEP_STALL_SECONDS {
            parts.push(format!("stalled {seconds} s"));
        } else {
            parts.push(format!("last step {seconds} s ago"));
        }
    }
    parts.join(" · ")
}

fn metrics_line(run: &TrainingRun) -> String {
    let mut parts = Vec::new();
    if let Some(loss) = run.latest_loss {
        parts.push(format!("loss {}", format_number(loss)));
    }
    if let Some(norm) = run.latest_grad_norm {
        parts.push(format!("grad_norm {}", format_number(norm)));
    }
    if let Some(rate) = run.learning_rate {
        parts.push(format!("lr {rate:.2e}"));
    }
    if let Some(tokens) = run.tokens_per_sec {
        parts.push(format!("{tokens:.0} tok/s"));
    }
    parts.join(" · ")
}

/// `r=`, `alpha=`, `dropout=`, a quantizacao e os modulos alvo, quando presentes.
pub fn lora_badges(run: &TrainingRun) -> Vec<String> {
    let Some(lora) = &run.lora else {
        return Vec::new();
    };
    lora_badge_text(lora, run.method)
}

fn lora_badge_text(lora: &LoraConfig, method: TrainingMethod) -> Vec<String> {
    let mut badges = vec![
        format!("r={}", lora.r),
        format!("alpha={}", alpha_text(lora.lora_alpha)),
    ];
    if let Some(dropout) = lora.lora_dropout {
        badges.push(format!("dropout={dropout}"));
    }
    match lora.quantization_bits {
        Some(bits) => badges.push(format!("{bits}bit")),
        None if method == TrainingMethod::Qlora => badges.push("qlora".to_string()),
        None => {}
    }
    if !lora.target_modules.is_empty() {
        badges.push(format!("targets={}", lora.target_modules.join(",")));
    }
    badges
}

fn alpha_text(alpha: f64) -> String {
    if alpha.fract().abs() < f64::EPSILON {
        format!("{alpha:.0}")
    } else {
        format!("{alpha}")
    }
}

fn series(history: &[StepMetric], field: impl Fn(&StepMetric) -> Option<f64>) -> Vec<f32> {
    history
        .iter()
        .map(|point| field(point).map_or(f32::NAN, |value| value as f32))
        .collect()
}

/// Uma celula de faixa: legenda e a serie. Menos de dois pontos nao e curva.
fn spark_cell(title: &str, values: &[f32]) -> Option<gtk::Box> {
    let finite: Vec<f32> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if finite.len() < 2 {
        return None;
    }
    let peak = finite.iter().copied().fold(f32::MIN, f32::max);
    let max = graph::nice_max(f64::from(peak), 1e-6, false);
    let strip = graph::Strip::new(1);
    strip.add_css_class("training-spark");
    strip.set_height_request(32);
    strip.set(&[values], max, values.len().max(2), None);
    strip.set_tooltip_text(Some(&format!(
        "{title}: {} points, peak {}",
        finite.len(),
        format_number(f64::from(peak))
    )));
    let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cell.append(&label(title, &["training-caption"]));
    cell.append(&strip);
    Some(cell)
}

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "critical",
        Severity::Medium | Severity::High => "warning",
        Severity::Info => "info",
    }
}

fn severity_class(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "sev-critical",
        Severity::Medium | Severity::High => "sev-warning",
        Severity::Info => "sev-info",
    }
}

fn advisory_source_label(source: AdvisorySource) -> &'static str {
    match source {
        AdvisorySource::Rules => "rules",
        AdvisorySource::Model => "model",
    }
}

fn finding_row(finding: &agentcenter_core::training::TrainingFinding) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let head = adw::WrapBox::builder()
        .child_spacing(6)
        .line_spacing(2)
        .build();
    head.append(&badge(
        severity_word(finding.severity),
        &[severity_class(finding.severity)],
    ));
    head.append(&label(finding.code.label(), &["training-meta", "numeric"]));
    row.append(&head);
    row.append(&wrapping_label(&finding.summary, &["training-finding"]));
    row.append(&wrapping_label(
        &format!("Action: {}", finding.action),
        &["training-caption"],
    ));
    row
}

fn advisory_box(advisory: &TrainingAdvisory) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
    card.add_css_class("training-advisory-box");
    card.append(&label(
        &format!("Advisory · {}", advisory_source_label(advisory.source)),
        &["training-caption"],
    ));
    card.append(&wrapping_label(&advisory.text, &["training-advisory"]));
    if let Some(reason) = &advisory.refused {
        card.append(&wrapping_label(
            &format!("Model refused: {reason}"),
            &["training-refused"],
        ));
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentcenter_core::training::{FindingCode, LoraConfig, TrainingFinding, TrainingFramework};
    use gtk::glib;
    use std::rc::Rc;

    fn gpu() -> GpuMetrics {
        GpuMetrics {
            index: 0,
            name: "NVIDIA RTX 4090".to_string(),
            vram_used_bytes: (14.8 * 1024.0 * 1024.0 * 1024.0) as u64,
            vram_total_bytes: 24 * 1024 * 1024 * 1024,
            utilization_pct: Some(71.0),
            temperature_c: Some(64),
            power_watts: Some(280.0),
        }
    }

    fn history() -> Vec<StepMetric> {
        [1.2, 1.0, 0.9, 1.9]
            .into_iter()
            .zip([0.5, 0.4, 0.6, 25.0])
            .enumerate()
            .map(|(index, (loss, norm))| StepMetric {
                step: index as u64 + 1,
                epoch: Some(1.0),
                loss: Some(loss),
                eval_loss: None,
                grad_norm: Some(norm),
                learning_rate: Some(0.0002),
                tokens_per_sec: Some(1234.5),
            })
            .collect()
    }

    fn report() -> TrainingReport {
        TrainingReport {
            generated_at_ms: 0,
            gpus: vec![gpu()],
            runs: vec![TrainingRunReport {
                run: TrainingRun {
                    pid: 4211,
                    framework: TrainingFramework::Trl,
                    method: TrainingMethod::Qlora,
                    cwd: "/runs/sft-lora".to_string(),
                    output_dir: Some("/runs/sft-lora".to_string()),
                    lora: Some(LoraConfig {
                        r: 16,
                        lora_alpha: 32.0,
                        lora_dropout: Some(0.05),
                        target_modules: vec!["q_proj".to_string(), "v_proj".to_string()],
                        peft_type: Some("LORA".to_string()),
                        task_type: Some("CAUSAL_LM".to_string()),
                        base_model: Some("Qwen/Qwen2.5-1.5B".to_string()),
                        quantization_bits: Some(4),
                    }),
                    global_step: 20,
                    max_steps: Some(100),
                    epoch: Some(1.0),
                    latest_loss: Some(1.9),
                    latest_eval_loss: Some(3.0),
                    latest_grad_norm: Some(25.0),
                    learning_rate: Some(0.0002),
                    tokens_per_sec: Some(1234.5),
                    history: history(),
                    gpu: Some(gpu()),
                    seconds_since_last_step: Some(12),
                    checkpoint_bytes: None,
                    last_non_finite_loss_step: None,
                    last_non_finite_grad_norm_step: None,
                },
                findings: vec![
                    TrainingFinding {
                        code: FindingCode::VramOomCritical,
                        severity: Severity::Critical,
                        summary: "GPU 0 VRAM at 98 % (23.5 GiB of 24.0 GiB)".to_string(),
                        action: "free VRAM now".to_string(),
                        required_facts: vec!["GPU 0".to_string()],
                    },
                    TrainingFinding {
                        code: FindingCode::GradNormExplosion,
                        severity: Severity::High,
                        summary: "gradient norm 25.0000 exceeds the 10.0 threshold".to_string(),
                        action: "enable gradient clipping at 1.0".to_string(),
                        required_facts: vec!["25.0000".to_string()],
                    },
                ],
                advisory: Some(TrainingAdvisory {
                    text: "GPU 0 VRAM at 98 % needs 1.2 GiB free before the next step.".to_string(),
                    source: AdvisorySource::Model,
                    refused: None,
                }),
            }],
        }
    }

    fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut out = vec![root.clone()];
        let mut child = root.first_child();
        while let Some(widget) = child {
            out.extend(descendants(&widget));
            child = widget.next_sibling();
        }
        out
    }

    fn texts(page: &TrainingPage) -> Vec<String> {
        descendants(page.widget.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .map(|l| l.label().to_string())
            .collect()
    }

    fn settle() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < until {
            let context = glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn present(page: &Rc<TrainingPage>, width: i32) -> gtk::Window {
        adw::init().expect("isolated Broadway display required");
        let window = gtk::Window::builder()
            .default_width(width)
            .default_height(640)
            .child(&page.widget)
            .build();
        window.present();
        settle();
        window
    }

    #[test]
    fn an_empty_report_shows_the_status_page_and_repeats_as_a_no_op() {
        gtk::test_synced(|| {
            adw::init().expect("isolated Broadway display required");
            let page = Rc::new(TrainingPage::new());
            assert!(page.shows_empty_state(), "nothing applied yet");
            assert!(page.apply(&TrainingReport::default()), "first empty draw");
            assert!(page.shows_empty_state());
            assert!(
                !page.apply(&TrainingReport::default()),
                "the same empty report rebuilds nothing"
            );
            assert!(!page.empty_page().title().is_empty());
            let window = present(&page, 360);
            assert!(
                page.empty_page().is_mapped(),
                "the empty page is drawn, not a blank stack"
            );
            window.close();
            settle();
        });
    }

    #[test]
    fn gpus_without_runs_still_render_the_gauge_and_a_plain_note() {
        gtk::test_synced(|| {
            adw::init().expect("isolated Broadway display required");
            let page = TrainingPage::new();
            let mut report = report();
            report.runs.clear();
            assert!(page.apply(&report));
            assert!(!page.shows_empty_state(), "a GPU is something to show");
            let labels = texts(&page);
            assert!(labels.iter().any(|l| l.contains("GPU 0")));
            assert!(
                labels
                    .iter()
                    .any(|l| l.contains("No SFT/LoRA training run")),
                "{labels:?}"
            );
        });
    }

    fn populated_page(width: i32) -> (Rc<TrainingPage>, gtk::Window, TrainingReport) {
        let page = Rc::new(TrainingPage::new());
        let report = report();
        assert!(page.apply(&report));
        let window = present(&page, width);
        (page, window, report)
    }

    #[test]
    fn the_populated_report_renders_badges_sparklines_findings_and_advisory() {
        gtk::test_synced(|| {
            let (page, window, _) = populated_page(1280);
            let labels = texts(&page);
            for expected in [
                "GPU 0 · NVIDIA RTX 4090",
                "14.8 / 24.0 GiB · 62 %",
                "71 % util · 64 °C · 280 W",
                "trl",
                "qlora",
                "pid 4211",
                "step 20 / 100 · epoch 1.00 · last step 12 s ago",
                "r=16",
                "alpha=32",
                "dropout=0.05",
                "4bit",
                "targets=q_proj,v_proj",
                "loss 1.9000 · grad_norm 25.0000 · lr 2.00e-4 · 1234 tok/s",
                "Loss",
                "Grad norm",
                "critical",
                "vram_oom_critical",
                "warning",
                "grad_norm_explosion",
                "Advisory · model",
            ] {
                assert!(
                    labels.iter().any(|l| l == expected),
                    "{expected:?} missing from {labels:?}"
                );
            }
            assert!(
                labels
                    .iter()
                    .any(|l| l.contains("GPU 0 VRAM at 98 % needs 1.2 GiB"))
            );
            let strips = descendants(page.widget.upcast_ref())
                .into_iter()
                .filter(|w| w.is::<graph::Strip>())
                .count();
            assert_eq!(strips, 2, "loss and grad norm, one strip each");
            let bars: Vec<gtk::ProgressBar> = descendants(page.widget.upcast_ref())
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::ProgressBar>().ok())
                .collect();
            assert_eq!(bars.len(), 1);
            assert!((bars[0].fraction() - 0.6167).abs() < 0.01);
            window.close();
            settle();
        });
    }

    #[test]
    fn the_page_fits_360_px_without_overflow() {
        gtk::test_synced(|| {
            let (page, window, _) = populated_page(360);
            settle();
            assert!(
                page.widget.width() <= 360,
                "page is {} px in a 360 px window",
                page.widget.width()
            );
            let problems = crate::measure::overflow(window.upcast_ref(), Some(360));
            assert!(problems.is_empty(), "overflow at 360 px: {problems:?}");
            window.close();
            settle();
        });
    }

    #[test]
    fn an_equal_report_is_a_no_op_and_a_changed_point_repaints() {
        gtk::test_synced(|| {
            let (page, window, report) = populated_page(1280);
            assert!(
                !page.apply(&report),
                "the report on screen is not drawn again"
            );
            let mut changed = report.clone();
            let run = &mut changed.runs[0].run;
            run.history.last_mut().unwrap().loss = Some(0.5);
            run.latest_loss = Some(0.5);
            assert!(page.apply(&changed), "one new loss point changes the card");
            let labels = texts(&page);
            assert!(
                labels.iter().any(|l| l.contains("loss 0.5000")),
                "the readout follows the new point: {labels:?}"
            );
            assert!(!labels.iter().any(|l| l.contains("loss 1.9000")));
            changed.runs[0].findings[0].severity = Severity::Info;
            assert!(page.apply(&changed), "a finding change rebuilds");
            assert!(texts(&page).iter().any(|l| l == "info"));
            window.close();
            settle();
        });
    }

    #[test]
    fn a_refused_advisory_says_why_it_fell_back_to_the_rules() {
        gtk::test_synced(|| {
            adw::init().expect("isolated Broadway display required");
            let page = TrainingPage::new();
            let mut report = report();
            report.runs[0].advisory = Some(TrainingAdvisory {
                text: "1 finding: GPU 0 VRAM at 98 %.".to_string(),
                source: AdvisorySource::Rules,
                refused: Some("invented number".to_string()),
            });
            assert!(page.apply(&report));
            let labels = texts(&page);
            assert!(labels.iter().any(|l| l == "Advisory · rules"));
            assert!(
                labels.iter().any(|l| l == "Model refused: invented number"),
                "{labels:?}"
            );
        });
    }

    #[test]
    fn the_lora_badges_hide_what_the_adapter_does_not_have() {
        let mut run = report().runs[0].run.clone();
        assert_eq!(
            lora_badges(&run),
            vec![
                "r=16",
                "alpha=32",
                "dropout=0.05",
                "4bit",
                "targets=q_proj,v_proj"
            ]
        );
        run.lora = Some(LoraConfig {
            r: 8,
            lora_alpha: 8.0,
            lora_dropout: None,
            target_modules: Vec::new(),
            peft_type: None,
            task_type: None,
            base_model: None,
            quantization_bits: None,
        });
        run.method = TrainingMethod::Qlora;
        assert_eq!(lora_badges(&run), vec!["r=8", "alpha=8", "qlora"]);
        run.lora = None;
        assert!(lora_badges(&run).is_empty());
    }

    #[test]
    fn a_single_point_history_draws_no_sparkline() {
        assert!(spark_cell("Loss", &[1.0]).is_none());
        assert!(spark_cell("Loss", &[f32::NAN, f32::NAN]).is_none());
    }
}
