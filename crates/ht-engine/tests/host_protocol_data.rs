//! 新 host 協定（`Request::Host` → `Response::Host`）的 Linux 端到端測試。
//!
//! 走真資料：`load_engine_data` → `EngineData::session_config(Mode::Mixed)` →
//! `Engine::with_factory`，所有請求都從 `Engine::handle` 進（不是直接呼叫
//! `HostSession`）。需要 `HT_TESTDATA`；資料不存在時照既有慣例跳過。

mod support;

use std::sync::Arc;

use ht_core::session::Session;
use ht_core::Mode;
use ht_engine::host::{FieldClass, FocusObs, HostAction, HostEvent, HostKey, NamedKey, TraceCase};
use ht_engine::{Engine, SessionFactory};
use ht_proto::{HostFrame, Request, Response, PROTOCOL_VERSION};

/// 走真資料的引擎：工廠每次依 `support::data()` 的
/// `EngineData::session_config(Mode::Mixed)` 建核心 Session。
fn engine() -> Engine {
    let factory: SessionFactory = Arc::new(|| {
        let data = support::data().expect("資料已載入");
        let mut config = data.session_config(Mode::Mixed);
        config.learning = false;
        Session::new(config)
    });
    let mut engine = Engine::with_factory(factory, None);
    let reply = engine.handle(Request::Hello {
        protocol: PROTOCOL_VERSION,
        client: "host-protocol-data".into(),
    });
    assert!(
        matches!(reply, Response::Ready { .. }),
        "握手要回 Ready：{reply:?}"
    );
    engine
}

fn host(engine: &mut Engine, event: HostEvent) -> HostFrame {
    let response = engine.handle(Request::Host { event });
    assert!(
        response.validate().is_ok(),
        "Host 回應要通過 validate：{response:?} / {:?}",
        response.validate()
    );
    match response {
        Response::Host { frame } => *frame,
        other => panic!("host op 應回 Host，得到 {other:?}"),
    }
}

fn key(engine: &mut Engine, ch: char) -> HostFrame {
    host(engine, HostEvent::Key(HostKey::char(ch)))
}

fn require_data() -> bool {
    if support::data().is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return false;
    }
    true
}

#[test]
fn raw_key_frame_and_probe_keep_state_and_revision() {
    if !require_data() {
        return;
    }
    let mut engine = engine();
    let frame = key(&mut engine, 'j');
    assert_eq!(frame.route, "key");
    assert_eq!(frame.action, HostAction::Consume);
    assert_eq!(frame.preedit(), "ㄨ");
    assert_eq!(frame.handled(), Some(true));
    assert!(!frame.english);
    let revision = frame.revision;
    assert!(revision >= 1, "畫面版本要遞增");
    let snapshot = engine.handle(Request::Snapshot);
    assert_eq!(
        frame.state, snapshot,
        "HostFrame.state 就是協定 State 的既有形狀"
    );

    let probed = host(&mut engine, HostEvent::Probe(HostKey::char('j')));
    assert_eq!(probed.action, HostAction::Consume);
    assert_eq!(probed.revision, revision, "Probe 不得推進 revision");
    assert_eq!(probed.preedit(), "ㄨ");
    assert_eq!(probed.handled(), Some(true));
    assert_eq!(
        engine.handle(Request::Snapshot),
        snapshot,
        "Probe 不得改變狀態"
    );

    let passed = host(
        &mut engine,
        HostEvent::Probe(HostKey::named(NamedKey::CapsLock)),
    );
    assert_eq!(passed.action, HostAction::Pass);
    assert_eq!(
        passed.revision, revision,
        "沒吃掉的 Probe 也不推進 revision"
    );
}

#[test]
fn probe_exposes_commit_first_for_page_down_while_composing() {
    if !require_data() {
        return;
    }
    let mut engine = engine();
    for ch in "ji".chars() {
        key(&mut engine, ch);
    }
    let before = host(&mut engine, HostEvent::Probe(HostKey::char('a')));
    assert_eq!(before.preedit(), "ㄨㄛ");
    let revision = before.revision;

    let probe = host(
        &mut engine,
        HostEvent::Probe(HostKey::named(NamedKey::PageDown)),
    );
    assert_eq!(probe.action, HostAction::Pass);
    assert!(
        probe.commit_first,
        "PageDown probe 要告訴 adapter 先 commit"
    );
    assert_eq!(probe.revision, revision, "Probe 不推進 revision");
    assert_eq!(probe.preedit(), "ㄨㄛ", "Probe 本身不改狀態");

    let page = host(
        &mut engine,
        HostEvent::Key(HostKey::named(NamedKey::PageDown)),
    );
    assert_eq!(page.action, HostAction::Pass);
    assert_eq!(page.committed(), Some("ㄨㄛ"));
    assert!(!page.commit_first, "Key 事件已 commit 完，不要重複要求");
    assert_eq!(page.preedit(), "");
}

#[test]
fn select_idle_and_toggle_through_the_host_op() {
    if !require_data() {
        return;
    }

    {
        let mut engine = engine();
        for ch in "ji3".chars() {
            key(&mut engine, ch);
        }
        let down = host(&mut engine, HostEvent::Key(HostKey::named(NamedKey::Down)));
        assert!(down.navigating(), "↓ 要開候選窗");
        assert!(!down.candidates().is_empty());
        let revision = down.revision;
        // 多問一次 Probe，確定不會讓畫面上的 revision 失效。
        let _ = host(&mut engine, HostEvent::Probe(HostKey::char('j')));
        let first = down.candidates()[0].clone();
        let selected = host(&mut engine, HostEvent::Select { revision, id: 0 });
        assert_eq!(selected.action, HostAction::Consume);
        assert!(!selected.navigating(), "點選後要收掉候選窗");
        assert!(
            selected.committed() == Some(first.as_str()) || selected.preedit() == first,
            "點選要套用第 0 個候選 {first:?}：{selected:?}"
        );
    }

    {
        // Idle：日文組字有內容時停頓重繪不得清空。
        let mut engine = engine();
        for ch in "kyou".chars() {
            key(&mut engine, ch);
        }
        let before_idle = host(&mut engine, HostEvent::Probe(HostKey::char('a')));
        assert!(!before_idle.preedit().is_empty(), "組字中應有假名預覽");
        let idle = host(&mut engine, HostEvent::Idle);
        assert_eq!(idle.action, HostAction::Consume);
        assert!(
            !idle.preedit().is_empty(),
            "Idle 不得把非空組字清掉：{:?}",
            idle
        );
    }

    {
        // Toggle：host 事件與舊 wrapper 的 toggle op 共用同一個 HostSession。
        let mut engine = engine();
        let toggled = host(&mut engine, HostEvent::Toggle);
        assert!(toggled.english);
        assert_eq!(toggled.action, HostAction::Consume);
        let in_english = key(&mut engine, 'a');
        assert_eq!(
            in_english.action,
            HostAction::Pass,
            "英文模式 printable 交還宿主"
        );
        let legacy = engine.handle(Request::Toggle);
        assert!(
            matches!(
                legacy,
                Response::State {
                    handled: Some(true),
                    ..
                }
            ),
            "舊 toggle op 要能切換中英：{legacy:?}"
        );
        let back = key(&mut engine, 'j');
        assert_eq!(back.action, HostAction::Consume, "切回中文後字母先送引擎");
        assert_eq!(back.preedit(), "ㄨ");
    }
}

#[test]
fn focus_blocked_is_fail_closed_and_restores_after_leaving() {
    if !require_data() {
        return;
    }
    let mut engine = engine();
    let first = key(&mut engine, 'j');
    assert_eq!(first.preedit(), "ㄨ");

    let blocked = host(
        &mut engine,
        HostEvent::Focus(FocusObs {
            field: FieldClass::Blocked,
            secure: false,
            focused: true,
        }),
    );
    assert_eq!(blocked.action, HostAction::Pass);
    assert_eq!(blocked.preedit(), "");
    assert_eq!(blocked.handled(), Some(false));

    let during = key(&mut engine, 'j');
    assert_eq!(during.route, "pass");
    assert_eq!(during.action, HostAction::Pass);
    assert_eq!(during.preedit(), "");
    let probe = host(&mut engine, HostEvent::Probe(HostKey::char('j')));
    assert_eq!(probe.action, HostAction::Pass);
    assert_eq!(probe.preedit(), "");

    let restored = host(
        &mut engine,
        HostEvent::Focus(FocusObs {
            field: FieldClass::Normal,
            secure: false,
            focused: true,
        }),
    );
    assert_eq!(restored.action, HostAction::Pass);
    assert_eq!(restored.preedit(), "ㄨ", "欄位恢復後重新呈現保留的組字");
}

#[test]
fn trace_cases_run_through_the_host_op() {
    if !require_data() {
        return;
    }
    let dir = ht_testdata::repo_testdata().join("host").join("traces");
    let mut cases: Vec<TraceCase> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("讀不到 {}：{err}", dir.display()))
        .map(|entry| entry.expect("目錄項目").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .map(|path| TraceCase::load(&path).unwrap_or_else(|err| panic!("{err}")))
        .collect();
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    assert!(!cases.is_empty(), "沒有任何 trace 案例");

    let mut failures = Vec::new();
    for case in &cases {
        let mut engine = engine();
        if case.english {
            let frame = host(&mut engine, HostEvent::Toggle);
            if !frame.english {
                failures.push(format!("{}：初始 english 切換失敗", case.name));
                continue;
            }
        }
        for (index, step) in case.steps.iter().enumerate() {
            let response = engine.handle(Request::Host { event: step.event });
            if let Err(err) = response.validate() {
                failures.push(format!(
                    "{} 第 {} 步：回應 validate 失敗：{err}",
                    case.name,
                    index + 1
                ));
                break;
            }
            let Response::Host { frame } = response else {
                failures.push(format!(
                    "{} 第 {} 步：應回 Host，得到 {response:?}",
                    case.name,
                    index + 1
                ));
                break;
            };
            if let Err(detail) = step.expect.check_host(&frame) {
                failures.push(format!(
                    "{} 第 {} 步（{:?}）：{detail}",
                    case.name,
                    index + 1,
                    step.event
                ));
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} 個 trace 案例有 {} 個失敗：\n{}",
        cases.len(),
        failures.len(),
        failures.join("\n")
    );
    eprintln!("host 協定 trace 案例：{} 個全部通過", cases.len());
}

#[test]
fn old_request_key_and_new_host_events_share_one_session() {
    if !require_data() {
        return;
    }
    let mut engine = engine();
    let legacy = engine.handle(Request::Key {
        key: ht_core::Key::char('j', false),
    });
    assert!(matches!(legacy, Response::State { .. }));
    let frame = key(&mut engine, 'i');
    assert_eq!(
        frame.preedit(),
        "ㄨㄛ",
        "舊 Key op 與新 Host 事件看的是同一個 Session"
    );
    let snapshot = engine.handle(Request::Snapshot);
    let Response::State { preedit, .. } = snapshot else {
        panic!("Snapshot 應回 State：{snapshot:?}");
    };
    assert_eq!(preedit, "ㄨㄛ");
}
