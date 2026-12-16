//! 跑一個 fixture：開連線、逐步送、比對預期、收報表。

use std::path::{Path, PathBuf};

use crate::driver::{Driver, Observation};
use crate::fixture::{DriverMode, Fixture};
use crate::transport::{Backend, EngineSession};

/// 一步的報表。
#[derive(Debug, Clone)]
pub struct StepReport {
    /// 第幾步（1 起算）。
    pub index: usize,
    /// 這個 step 的動作（`key:h`、`event:{...}`）。
    pub label: String,
    /// 這一步之後的觀察值。
    pub observation: Observation,
    /// 這一步送出的請求（JSON）。
    pub sent: Vec<String>,
    /// 這一步的預期不符（每條是一行原因）。
    pub failures: Vec<String>,
    /// 非致命提醒（例如 `observed` 與現在不同）。
    pub notes: Vec<String>,
}

/// 一個 fixture 的報表。
#[derive(Debug, Clone)]
pub struct CaseReport {
    /// fixture 名稱。
    pub name: String,
    /// fixture 檔案路徑（如果來自檔案）。
    pub path: Option<PathBuf>,
    /// driver 模式。
    pub driver: DriverMode,
    /// 每一步的結果。
    pub steps: Vec<StepReport>,
    /// 案例層級的失敗（格式、開啟引擎、expect_document…）。
    pub failures: Vec<String>,
    /// 跑完後的虛擬文件。
    pub document: String,
}

impl CaseReport {
    /// 這個案例通過了沒。
    pub fn ok(&self) -> bool {
        self.failures.is_empty() && self.steps.iter().all(|step| step.failures.is_empty())
    }

    /// 失敗總數（步驟 + 案例層級）。
    pub fn failure_count(&self) -> usize {
        self.failures.len()
            + self
                .steps
                .iter()
                .map(|step| step.failures.len())
                .sum::<usize>()
    }

    /// 人類可讀的報表（`print_steps` 時逐步印出觀察值）。
    pub fn render(&self, print_steps: bool) -> String {
        let mut out = String::new();
        let mut header = format!("== {}", self.name);
        header.push_str(&format!("（{} driver）", driver_name(self.driver)));
        if let Some(path) = &self.path {
            header.push_str(&format!(" {}", path.display()));
        }
        out.push_str(&header);
        out.push('\n');
        for step in &self.steps {
            if print_steps || !step.failures.is_empty() {
                out.push_str(&format!(
                    "  {:<3} {:<16} {}\n",
                    step.index,
                    step.label,
                    step.observation.summary()
                ));
            }
            for note in &step.notes {
                out.push_str(&format!("      note：{note}\n"));
            }
            for failure in &step.failures {
                out.push_str(&format!(
                    "      FAIL 第 {} 步（{}）：{failure}\n",
                    step.index, step.label
                ));
                out.push_str(&format!("        實際：{}\n", step.observation.summary()));
                out.push_str(&format!("        送出的請求：{}\n", requests(&step.sent)));
            }
        }
        for failure in &self.failures {
            out.push_str(&format!("      FAIL {failure}\n"));
        }
        out.push_str(&format!(
            "{} {}\n",
            if self.ok() { "PASS" } else { "FAIL" },
            self.name
        ));
        out
    }
}

/// 請求清單的一行文字。
fn requests(sent: &[String]) -> String {
    if sent.is_empty() {
        return "（沒有送出請求）".to_string();
    }
    sent.iter()
        .map(|line| compact_request(line))
        .collect::<Vec<_>>()
        .join("  ")
}

/// 把一行請求 JSON 壓成單行；太長就截斷。
fn compact_request(line: &str) -> String {
    let text: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    if text.chars().count() <= 240 {
        text
    } else {
        let head: String = text.chars().take(240).collect();
        format!("{head}…")
    }
}

fn driver_name(driver: DriverMode) -> &'static str {
    match driver {
        DriverMode::Adapter => "adapter",
        DriverMode::Raw => "raw",
    }
}

/// 把一個 fixture 跑完，回傳報表。
///
/// 任何錯誤（格式、seed 不見、引擎開不起來、握手失敗、預期不符）都收進
/// [`CaseReport`]，不 panic：`run-all` 要能繼續跑其他檔案。
pub fn run_fixture(backend: &mut dyn Backend, fixture: &Fixture, base_dir: &Path) -> CaseReport {
    let name = if fixture.name.is_empty() {
        "unnamed".to_string()
    } else {
        fixture.name.clone()
    };
    let mut report = CaseReport {
        name,
        path: None,
        driver: fixture.driver,
        steps: Vec::new(),
        failures: Vec::new(),
        document: String::new(),
    };
    if let Err(errors) = fixture.validate(Some(base_dir)) {
        report.failures.extend(errors);
        return report;
    }
    let seed = match fixture.settings.seed_dir(base_dir) {
        Ok(seed) => seed,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let transport = match backend.open(&fixture.settings, seed.as_deref(), &report.name) {
        Ok(transport) => transport,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let session = match EngineSession::connect(transport, fixture.settings.reset_personal()) {
        Ok(session) => session,
        Err(err) => {
            report.failures.push(err);
            return report;
        }
    };
    let mut driver = Driver::new(session, fixture.driver);
    if fixture.settings.english {
        if let Err(err) = driver.toggle() {
            report
                .failures
                .push(format!("起始英文模式（toggle）失敗：{err}"));
            return report;
        }
    }
    // 中途停下來（token 壞掉、引擎請求失敗、預期不符）就不再檢查
    // `expect_document`：後面的步驟沒跑，文件當然不完整，那不是第二個 bug。
    let mut aborted = false;
    for (index, step) in fixture.steps.iter().enumerate() {
        let index = index + 1;
        let label = step.label();
        let action = match step.action() {
            Ok(action) => action,
            Err(err) => {
                report.steps.push(StepReport {
                    index,
                    label,
                    observation: driver.observation(),
                    sent: Vec::new(),
                    failures: vec![err],
                    notes: Vec::new(),
                });
                aborted = true;
                break;
            }
        };
        let run = match driver.apply(&action) {
            Ok(run) => run,
            Err(err) => {
                report.steps.push(StepReport {
                    index,
                    label,
                    observation: driver.observation(),
                    sent: Vec::new(),
                    failures: vec![format!("引擎請求失敗：{err}")],
                    notes: Vec::new(),
                });
                aborted = true;
                break;
            }
        };
        let mut failures = Vec::new();
        if let Err(detail) = step.expect.check(&run.observation, run.revision_before) {
            failures.push(detail);
        }
        let mut notes = Vec::new();
        if let Some(recorded) = &step.observed {
            let diff = observation_diff(recorded, &run.observation);
            if !diff.is_empty() {
                notes.push(format!("observed（錄製時）與現在不同：{}", diff.join("；")));
            }
        }
        report.steps.push(StepReport {
            index,
            label,
            observation: run.observation,
            sent: run.sent,
            failures,
            notes,
        });
        if report
            .steps
            .last()
            .is_some_and(|step| !step.failures.is_empty())
        {
            // 預期不符就停在這裡：後面的步驟是建立在這一步的狀態上，繼續跑
            // 只會產生一連串衍生失敗。
            aborted = true;
            break;
        }
    }
    report.document = driver.document().to_string();
    if aborted {
        return report;
    }
    if let Some(expected) = &fixture.expect_document {
        if &report.document != expected {
            report.failures.push(format!(
                "expect_document 預期 {expected:?}，實際 {:?}",
                report.document
            ));
        }
    }
    report
}

/// 兩個觀察值不同的欄位（`observed` 比對用）。
fn observation_diff(recorded: &Observation, actual: &Observation) -> Vec<String> {
    let left = match serde_json::to_value(recorded) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => return Vec::new(),
    };
    let right = match serde_json::to_value(actual) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => return Vec::new(),
    };
    let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut diffs = Vec::new();
    for key in keys {
        let a = left.get(key);
        let b = right.get(key);
        if a != b {
            diffs.push(format!(
                "{key}：錄製 {}，現在 {}",
                short_value(a),
                short_value(b)
            ));
        }
    }
    diffs
}

/// diff 顯示用：長字串砍到 120 字元（候選清單可能上百項）。
fn short_value(value: Option<&serde_json::Value>) -> String {
    let Some(value) = value else {
        return "（沒有）".to_string();
    };
    let text = value.to_string();
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 找出一個目錄裡的 fixture 檔（排序，只收 `.json`）。
pub fn fixtures_in_dir(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|err| format!("讀不到 {}：{err}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    Ok(paths)
}
