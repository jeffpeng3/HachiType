//! corpus 的端到端測試：真資料根的 lexicon／mozc 字典 → 產生 fixture →
//! in-process 引擎重播確認 `expect_document`、非首選 `select` 紀錄與報告。
//!
//! 需要真資料（`HT_TESTDATA`／repo 兄弟目錄 `hachitype-data`）；缺資料照
//! `ht_testdata::report_missing` 慣例跳過。不碰網路（文字直接放進測試）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use ht_replay::corpus::{ChunkKind, JaFallback};
use ht_replay::{
    generate_corpus, run_fixture, CorpusOptions, CorpusReport, CorpusSource, Fixture,
    InProcessBackend, Readings, SplitRules,
};

/// 真資料根目錄；沒有就回 `None`（呼叫端走 `report_missing`）。
fn data_root() -> Option<PathBuf> {
    let root = ht_testdata::root()?;
    let needed = ["lexicon/chars.tsv", "lexicon/words.tsv"];
    if !root.is_dir() || needed.iter().any(|rel| !root.join(rel).is_file()) {
        return None;
    }
    Some(root)
}

/// 缺資料就照慣例跳過（`HT_REQUIRE_DATA=1` 時 panic）。
fn require_data() -> Option<PathBuf> {
    let root = data_root();
    if root.is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA（lexicon）");
    }
    root
}

/// in-process 後端（資料只載入一次，整個 test binary 共用）。
fn in_process(data: &Path) -> MutexGuard<'static, InProcessBackend> {
    static BACKEND: OnceLock<(PathBuf, Mutex<InProcessBackend>)> = OnceLock::new();
    let entry = BACKEND.get_or_init(|| {
        (
            data.to_path_buf(),
            Mutex::new(InProcessBackend::load(data).expect("載入引擎資料")),
        )
    });
    assert_eq!(entry.0, data, "測試內的資料根要一致");
    entry.1.lock().unwrap_or_else(|err| err.into_inner())
}

fn options(expect_document: bool) -> CorpusOptions {
    CorpusOptions {
        split: SplitRules::default(),
        expect_document,
        ja_fallback: JaFallback::Unicode,
    }
}

/// 產生 fixture、寫進暫存目錄、回傳報告與每個 fixture（含寫出的路徑）。
fn generate(
    backend: &mut InProcessBackend,
    data: &Path,
    text: &str,
    options: &CorpusOptions,
) -> (CorpusReport, Vec<(String, Fixture)>) {
    let readings = Readings::load(data, text).expect("載入讀音");
    let source = CorpusSource {
        name: "sample".to_string(),
        url: Some("https://example.invalid/page".to_string()),
        path: None,
        retrieved: Some("2026-12-16".to_string()),
    };
    let dir = std::env::temp_dir().join(format!(
        "ht-replay-corpus-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("時間")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("建暫存目錄");
    let mut fixtures = Vec::new();
    let report = {
        let mut writer = |file_name: &str, fixture: &Fixture| -> Result<String, String> {
            let path = dir.join(file_name);
            fixture.save(&path)?;
            fixtures.push((path.display().to_string(), fixture.clone()));
            Ok(path.display().to_string())
        };
        generate_corpus(
            backend,
            text,
            &readings,
            &source,
            options,
            Some(&mut writer),
        )
    };
    let _ = std::fs::remove_dir_all(&dir);
    (report, fixtures)
}

#[test]
fn corpus_generates_zh_en_punct_fixtures_that_replay_in_process() {
    let Some(data) = require_data() else {
        return;
    };
    let text = "我今天很好。\nHello, world!\n「早安」";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.segments, 4, "{}", report.render());
    assert_eq!(report.failed, 0, "{}", report.render());
    assert_eq!(report.ok, 4, "{}", report.render());
    assert_eq!(fixtures.len(), 4);

    for (_, fixture) in &fixtures {
        fixture.validate(None).expect("fixture 格式");
        let source = fixture.source.as_ref().expect("source");
        assert_eq!(source.kind, "corpus");
        assert_eq!(source.url.as_deref(), Some("https://example.invalid/page"));
        assert_eq!(source.retrieved.as_deref(), Some("2026-12-16"));
        assert!(
            source
                .note
                .as_deref()
                .is_some_and(|note| note.contains("segment")),
            "{:?}",
            source.note
        );
        // 穩定格式：序列化→解析→再序列化逐位元組相同。
        let json = fixture.to_json().expect("序列化");
        assert!(json.ends_with('\n'));
        let again = Fixture::parse(&json).expect("再解析");
        assert_eq!(json, again.to_json().expect("再序列化"));

        // 真的用引擎重播這個 fixture：expect_document 與每步 expect 都要過。
        let case = run_fixture(&mut *backend, fixture, Path::new("."));
        assert!(
            case.ok(),
            "fixture {} 重播失敗：\n{}",
            fixture.name,
            case.render(true)
        );
    }

    // 每個 fixture 的 expect_document 就是原 segment（沒有 normalize 差異）。
    let docs: Vec<&str> = fixtures
        .iter()
        .filter_map(|(_, fixture)| fixture.expect_document.as_deref())
        .collect();
    for want in ["我今天很好。", "Hello,", "world!", "「早安」"] {
        assert!(docs.contains(&want), "缺 {want:?}：{docs:?}");
    }
    assert_eq!(docs.len(), 4, "{docs:?}");

    // 全形引號「與」是前導變體的第 2 項（首選是 ［／］）：報告要有非首選與
    // selected_index，fixture 要有多個 select step 且重播通過（上面已重播）。
    let punct_non_first: Vec<_> = report
        .non_first_choice()
        .into_iter()
        .filter(|(_, chunk)| chunk.kind == "punct")
        .collect();
    let targets: Vec<&str> = punct_non_first
        .iter()
        .map(|(_, chunk)| chunk.target.as_str())
        .collect();
    for want in ["「", "」"] {
        assert!(targets.contains(&want), "{targets:?}\n{}", report.render());
    }
    for (_, chunk) in &punct_non_first {
        assert_eq!(chunk.method, "prefix-variant", "{chunk:?}");
        assert_eq!(chunk.first_choice, Some(false), "{chunk:?}");
        assert_eq!(chunk.selected_index, Some(1), "{chunk:?}");
        assert!(chunk.candidate_count.is_some(), "{chunk:?}");
    }
    let quotes = fixtures
        .iter()
        .find(|(_, fixture)| fixture.expect_document.as_deref() == Some("「早安」"))
        .map(|(_, fixture)| fixture)
        .expect("「早安」 fixture");
    let selects = quotes
        .steps
        .iter()
        .filter(|step| step.select.is_some())
        .count();
    assert_eq!(selects, 2, "{:?}", quotes.steps);
}

#[test]
fn corpus_records_non_first_choice_zh_candidate_with_select_step() {
    let Some(data) = require_data() else {
        return;
    };
    // 「紫」的注音是 ㄗˇ；首選是子，紫在第 4 項（依資料可能不同，但一定不是首選）。
    let text = "紫";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.failed, 0, "{}", report.render());
    let entry = &report.entries[0];
    let chunk = &entry.chunks[0];
    assert_eq!(chunk.kind, "zh");
    assert_eq!(chunk.target, "紫");
    assert_eq!(chunk.method, "zhuyin");
    assert_eq!(chunk.first_choice, Some(false), "{}", report.render());
    let index = chunk.selected_index.expect("selected_index");
    assert!(index > 0, "index={index}");
    assert!(
        chunk.candidate_count.is_some_and(|count| count > index),
        "{chunk:?}"
    );
    assert_eq!(chunk.candidates.get(index).map(String::as_str), Some("紫"));

    let (_, fixture) = &fixtures[0];
    assert_eq!(fixture.expect_document.as_deref(), Some("紫"));
    let select_steps: Vec<_> = fixture
        .steps
        .iter()
        .filter(|step| step.select.is_some())
        .collect();
    assert_eq!(select_steps.len(), 1, "{:?}", fixture.steps);
    let select = select_steps[0];
    assert_eq!(select.select, Some(index));
    assert_eq!(select.expect.selected_index, Some(index));
    assert_eq!(select.expect.selected.as_deref(), Some("紫"));
    assert_eq!(
        select.expect.first_choice.as_deref(),
        chunk.candidates.first().map(String::as_str)
    );
    let case = run_fixture(&mut *backend, fixture, Path::new("."));
    assert!(case.ok(), "{}", case.render(true));
}

#[test]
fn corpus_japanese_readings_work_and_kana_falls_back_to_unicode() {
    let Some(data) = require_data() else {
        return;
    };
    let root = data.join("mozc-3.35.6354");
    if !root.join("dictionary00.txt").is_file() {
        ht_testdata::report_missing("缺少 mozc 字典：mozc-*/dictionary*.txt");
        return;
    }
    let text = "今日は、\nの";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.segments, 2, "{}", report.render());
    assert_eq!(report.failed, 0, "{}", report.render());

    let first = &report.entries[0];
    assert_eq!(first.text, "今日は、");
    assert_eq!(first.chunks[0].kind, "ja");
    assert_eq!(first.chunks[0].target, "今日");
    assert_eq!(first.chunks[0].method, "romaji");
    assert_eq!(first.chunks[0].reading.as_deref(), Some("きょう"));
    assert!(fixtures
        .iter()
        .any(|(_, fixture)| { fixture.expect_document.as_deref() == Some("今日は、") }));

    // 「の」的讀音 no 會被混打當成注音：報告要標出來，並用 Unicode 前導。
    let second = &report.entries[1];
    assert_eq!(second.text, "の");
    let chunk = &second.chunks[0];
    assert_eq!(chunk.kind, "ja");
    assert_eq!(chunk.method, "unicode", "{}", report.render());
    assert!(
        chunk.notes.iter().any(|note| note.contains("讀音鍵")),
        "{:?}",
        chunk.notes
    );
    assert!(fixtures
        .iter()
        .any(|(_, fixture)| fixture.expect_document.as_deref() == Some("の")));

    for (_, fixture) in &fixtures {
        let case = run_fixture(&mut *backend, fixture, Path::new("."));
        assert!(case.ok(), "{}", case.render(true));
    }

    // 嚴格模式：不退回 Unicode，這一段就失敗、不產生 fixture。
    let strict = CorpusOptions {
        split: SplitRules::default(),
        expect_document: true,
        ja_fallback: JaFallback::Fail,
    };
    let (strict_report, strict_fixtures) = generate(&mut backend, &data, text, &strict);
    assert_eq!(strict_report.failed, 1, "{}", strict_report.render());
    assert_eq!(strict_report.ok, 1, "{}", strict_report.render());
    let failed = &strict_report.entries[1];
    assert_eq!(failed.status, "failed");
    assert!(failed.chunks.is_empty(), "{:?}", failed.chunks);
    assert!(!failed.failures.is_empty(), "要有失敗原因");
    assert_eq!(strict_fixtures.len(), 1);
}

#[test]
fn corpus_reports_missing_zh_reading_without_fake_pass() {
    let Some(data) = require_data() else {
        return;
    };
    // U+20000 是漢字但不是 lexicon 的字：沒有讀音就要失敗，不能偷偷用別的方式過。
    let text = "𠀀";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.segments, 1, "{}", report.render());
    assert_eq!(report.ok, 0, "{}", report.render());
    assert_eq!(report.failed, 1, "{}", report.render());
    assert!(fixtures.is_empty());
    let entry = &report.entries[0];
    assert_eq!(entry.status, "failed");
    assert!(entry.fixture.is_none());
    assert!(
        entry
            .failures
            .iter()
            .any(|failure| failure.contains("讀音")),
        "{:?}",
        entry.failures
    );
    // 讀音失敗的輸入單位不會進 chunks（沒有成功的 chunk），失敗原因在 failures。
    assert!(entry.chunks.is_empty(), "{:?}", entry.chunks);
    assert!(entry.failures[0].contains("zh"), "{:?}", entry.failures);
}

#[test]
fn corpus_no_expect_still_runs_and_reports_document() {
    let Some(data) = require_data() else {
        return;
    };
    let text = "早安。";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(false));
    assert_eq!(report.failed, 0, "{}", report.render());
    assert_eq!(fixtures.len(), 1);
    let (_, fixture) = &fixtures[0];
    assert!(
        fixture.expect_document.is_none(),
        "--no-expect 不寫 expect_document"
    );
    fixture.validate(None).expect("fixture 格式");
    let case = run_fixture(&mut *backend, fixture, Path::new("."));
    assert!(case.ok(), "{}", case.render(true));
    assert_eq!(case.document, "早安。");
    // chunk 種類：中文 + 全形句號。
    let kinds: Vec<&str> = report.entries[0]
        .chunks
        .iter()
        .map(|chunk| chunk.kind.as_str())
        .collect();
    assert_eq!(kinds, vec!["zh", "punct"], "{}", report.render());
    // 全形標點用反引號前導。
    assert_eq!(report.entries[0].chunks[1].method, "prefix");
}

#[test]
fn corpus_accepts_zh_word_committed_from_preedit() {
    let Some(data) = require_data() else {
        return;
    };
    // 「你好」是詞庫詞：候選窗只列最後一個音節（首選 好），但 Enter 送出的
    // 是整段 preedit「你好」。引擎送得出來就要算成功，不能判失敗。
    let text = "你好";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.segments, 1, "{}", report.render());
    assert_eq!(report.failed, 0, "{}", report.render());
    assert_eq!(report.ok, 1, "{}", report.render());
    let chunk = &report.entries[0].chunks[0];
    assert_eq!(chunk.kind, "zh");
    assert_eq!(chunk.target, "你好");
    assert_eq!(chunk.method, "zhuyin");
    // 不是從候選清單選的：first_choice／selected_index 都是 None。
    assert_eq!(chunk.first_choice, None, "{}", report.render());
    assert_eq!(chunk.selected_index, None);
    assert!(
        chunk.candidate_count.is_some_and(|count| count > 0),
        "{chunk:?}"
    );
    assert_eq!(chunk.keys.last().map(String::as_str), Some("Enter"));
    assert!(report.non_first_choice().is_empty(), "{}", report.render());

    assert_eq!(fixtures.len(), 1);
    let (_, fixture) = &fixtures[0];
    assert_eq!(fixture.expect_document.as_deref(), Some("你好"));
    assert!(
        fixture.steps.iter().all(|step| step.select.is_none()),
        "{:?}",
        fixture.steps
    );
    let case = run_fixture(&mut *backend, fixture, Path::new("."));
    assert!(case.ok(), "{}", case.render(true));
    assert_eq!(case.document, "你好");
}

#[test]
fn corpus_unicode_multi_char_is_not_reported_as_non_first_choice() {
    let Some(data) = require_data() else {
        return;
    };
    // 「あいう」的讀音鍵被混打時走 Unicode 前導；候選窗可能含目標（例如
    // ["う", "あいう"]），但那是 preedit 直接插入、不是從候選清單選的：
    // first_choice／selected_index 都要是 None，報告不能印出假 index=0。
    let text = "あいう";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.failed, 0, "{}", report.render());
    let chunk = &report.entries[0].chunks[0];
    assert_eq!(chunk.kind, "ja");
    assert_eq!(chunk.target, "あいう");
    assert_eq!(chunk.method, "unicode", "{}", report.render());
    assert_eq!(chunk.first_choice, None);
    assert_eq!(chunk.selected_index, None);
    assert!(
        chunk
            .candidates
            .iter()
            .any(|candidate| candidate == "あいう"),
        "{:?}",
        chunk.candidates
    );
    assert!(report.non_first_choice().is_empty(), "{}", report.render());
    let rendered = report.render();
    assert!(rendered.contains("非首選（0 筆）"), "{rendered}");
    assert!(!rendered.contains("index="), "{rendered}");

    assert_eq!(fixtures.len(), 1);
    let (_, fixture) = &fixtures[0];
    assert_eq!(fixture.expect_document.as_deref(), Some("あいう"));
    assert!(
        fixture.steps.iter().all(|step| step.select.is_none()),
        "{:?}",
        fixture.steps
    );
    let case = run_fixture(&mut *backend, fixture, Path::new("."));
    assert!(case.ok(), "{}", case.render(true));
    assert_eq!(case.document, "あいう");
}

#[test]
fn corpus_handles_ascii_plus_and_unicode_fallback_chars() {
    let Some(data) = require_data() else {
        return;
    };
    // 字面 '+' 不能因為是修飾鍵分隔符就失敗；前導表沒有的全形／其他字元
    // （＋、😀、——）要能走到 Unicode 前導，不能被探測鍵的錯誤卡住。
    let text = "a+b\n＋\n😀\n——";
    let mut backend = in_process(&data);
    let (report, fixtures) = generate(&mut backend, &data, text, &options(true));
    assert_eq!(report.segments, 4, "{}", report.render());
    assert_eq!(report.failed, 0, "{}", report.render());
    assert_eq!(report.ok, 4, "{}", report.render());
    assert_eq!(fixtures.len(), 4);
    let docs: Vec<&str> = fixtures
        .iter()
        .filter_map(|(_, fixture)| fixture.expect_document.as_deref())
        .collect();
    for want in ["a+b", "＋", "😀", "——"] {
        assert!(
            docs.contains(&want),
            "缺 {want:?}：{docs:?}\n{}",
            report.render()
        );
    }
    // ASCII 的 '+' 是字面按鍵（token 就是 "+"）。
    let plus = report.entries[0]
        .chunks
        .iter()
        .find(|chunk| chunk.target == "a+b")
        .expect("a+b chunk");
    assert_eq!(plus.kind, "ascii");
    assert!(plus.keys.iter().any(|key| key == "+"), "{:?}", plus.keys);
    // 全形加號 `＋` 已在前導表：`` ` ``＋`+`（不是 Unicode）。
    let fullwidth_plus = report.entries[1]
        .chunks
        .iter()
        .find(|chunk| chunk.target == "＋")
        .expect("＋ chunk");
    assert_eq!(fullwidth_plus.method, "prefix", "{}", report.render());
    assert!(
        fullwidth_plus.keys.iter().any(|key| key == "+"),
        "{:?}",
        fullwidth_plus.keys
    );
    // 「😀」「—」不是前導表裡的字元（或前導不產生），要走 unicode 前導。
    let emoji = report.entries[2]
        .chunks
        .iter()
        .find(|chunk| chunk.target == "😀")
        .expect("😀 chunk");
    assert_eq!(emoji.method, "unicode", "{}", report.render());
    assert!(emoji.keys.iter().any(|key| key == "u"), "{:?}", emoji.keys);
    let dashes = &report.entries[3];
    assert_eq!(dashes.chunks.len(), 2, "{}", report.render());
    for chunk in &dashes.chunks {
        assert_eq!(chunk.target, "—");
        assert_eq!(chunk.method, "unicode", "{}", report.render());
    }

    for (_, fixture) in &fixtures {
        fixture.validate(None).expect("fixture 格式");
        let case = run_fixture(&mut *backend, fixture, Path::new("."));
        assert!(
            case.ok(),
            "fixture {}:\n{}",
            fixture.name,
            case.render(true)
        );
    }
}

#[test]
fn corpus_plan_kinds_cover_expected_languages() {
    // 真的資料根：確認 planner 把中英日標點分到正確的種類（不開引擎）。
    let Some(data) = require_data() else {
        return;
    };
    let text = "今天 hello，今日は";
    let readings = Readings::load(&data, text).expect("載入讀音");
    let chunks = ht_replay::plan_chunks("今天 hello，今日は", &readings);
    let pairs: Vec<(ChunkKind, &str)> = chunks
        .iter()
        .map(|chunk| (chunk.kind, chunk.target.as_str()))
        .collect();
    assert!(pairs.contains(&(ChunkKind::Ascii, "hello")), "{pairs:?}");
    assert!(pairs.contains(&(ChunkKind::Space, " ")), "{pairs:?}");
    assert!(pairs.contains(&(ChunkKind::Punct, "，")), "{pairs:?}");
    assert!(
        pairs
            .iter()
            .any(|(kind, target)| *kind == ChunkKind::Ja && *target == "今日"),
        "{pairs:?}"
    );
    assert!(
        pairs
            .iter()
            .any(|(kind, target)| *kind == ChunkKind::Ja && *target == "は"),
        "{pairs:?}"
    );
    assert!(
        pairs
            .iter()
            .any(|(kind, target)| *kind == ChunkKind::Zh && *target == "今天"),
        "{pairs:?}"
    );
}
