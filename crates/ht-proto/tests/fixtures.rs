//! 線格式凍結測試：用手寫 JSON fixture 鎖住 v6 協定的欄位名稱、型別與預設值。
//!
//! 每個 fixture 都先反序列化成對應型別，再序列化回去，與原 fixture 做語意比較
//! （`serde_json::Value` 相等，因此鍵順序與空白不計）。這樣欄位被改名、換型別
//! 或被拿掉預設值時，測試會直接失敗。
//!
//! fixture 一律手寫，不可用 `serde_json::to_string` 產生，否則等於拿實作測自己。

use std::fs;
use std::path::PathBuf;

use ht_proto::{
    CandidateSource, ErrorCode, HostAction, HostEvent, HostFrame, HostKey, Key, KeyCode, Request,
    RequestEnvelope, Response, ResponseEnvelope, PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// `docs/proto.md` 的內容，用來比對版本號與 `PROTOCOL_VERSION` 是否一致。
const PROTO_DOC: &str = include_str!("../../../docs/proto.md");

/// 讀取 fixture 的原始文字。
fn read_fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("讀不到 {}: {err}", path.display()))
}

/// 把 fixture 解析成 `serde_json::Value`，供語意比較使用。
fn fixture_value(name: &str) -> Value {
    serde_json::from_str(&read_fixture(name))
        .unwrap_or_else(|err| panic!("{name} 不是合法 JSON: {err}"))
}

/// 反序列化 fixture、再序列化回去，並確認兩邊語意相等。
fn round_trip<T>(name: &str) -> T
where
    T: DeserializeOwned + Serialize,
{
    let text = read_fixture(name);
    let parsed: T = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("{name} 無法解析成協定型別: {err}"));
    let again = serde_json::to_string(&parsed)
        .unwrap_or_else(|err| panic!("{name} 解析後無法序列化: {err}"));
    let serialized: Value = serde_json::from_str(&again)
        .unwrap_or_else(|err| panic!("{name} 序列化結果不是合法 JSON: {err}"));
    assert_eq!(
        fixture_value(name),
        serialized,
        "{name} 序列化後與 fixture 語意不同；線格式被改動了"
    );
    parsed
}

/// 從 `docs/proto.md` 取出宣告的 `PROTOCOL_VERSION`。
fn doc_declared_version() -> u32 {
    let line = PROTO_DOC
        .lines()
        .find(|line| line.starts_with("`PROTOCOL_VERSION = "))
        .expect("docs/proto.md 缺少 `PROTOCOL_VERSION = N` 宣告");
    let digits: String = line
        .trim_start_matches("`PROTOCOL_VERSION = ")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or_else(|err| panic!("docs/proto.md 的版本號不是整數: {err}"))
}

#[test]
fn request_hello_round_trips() {
    let request: Request = round_trip("request_hello.json");
    assert_eq!(
        request,
        Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "ht-tsf/0.1.0".into(),
        }
    );
}

#[test]
fn request_key_round_trips() {
    let request: Request = round_trip("request_key.json");
    assert_eq!(
        request,
        Request::Key {
            key: Key::new(KeyCode::Char('ㄇ'), Some('ㄇ'), false),
        }
    );
}

#[test]
fn request_toggle_round_trips_as_legacy_compat() {
    // v8 恢復舊 wrapper 的 toggle op：委派到 HostSession 切換中英。
    let request: Request = round_trip("request_toggle.json");
    assert_eq!(request, Request::Toggle);
}

#[test]
fn request_host_round_trips() {
    let request: Request = round_trip("request_host.json");
    assert_eq!(
        request,
        Request::Host {
            event: HostEvent::Key(HostKey::char('j')),
        }
    );
}

#[test]
fn response_host_round_trips_and_validates() {
    let response: Response = round_trip("response_host.json");
    assert!(response.validate().is_ok());
    let Response::Host { frame } = response else {
        panic!("應是 Host");
    };
    assert_eq!(frame.route, "key");
    assert_eq!(frame.action, HostAction::Consume);
    assert_eq!(frame.preedit(), "ㄨ");
    assert_eq!(frame.handled(), Some(true));
    assert_eq!(frame.revision, 1);
    assert_eq!(frame.candidates(), &[] as &[String]);

    let bad = HostFrame {
        route: "key".into(),
        action: HostAction::Consume,
        committed: "我".into(),
        state: Response::state(ht_core::Snapshot::from_preedit("")),
        revision: 1,
        english: false,
        commit_first: false,
    };
    assert!(bad.validate().is_err(), "committed 不一致要拒絕");
    let wrong_state = HostFrame {
        route: "none".into(),
        action: HostAction::Pass,
        committed: String::new(),
        state: Response::Acknowledged { session: 0 },
        revision: 0,
        english: false,
        commit_first: false,
    };
    assert!(
        wrong_state.validate().is_err(),
        "state 只能是 state／committed"
    );
}

#[test]
fn response_host_probe_commit_first_round_trips_and_validates() {
    let response: Response = round_trip("response_host_probe.json");
    assert!(response.validate().is_ok());
    let Response::Host { frame } = response else {
        panic!("應是 Host");
    };
    assert_eq!(frame.action, HostAction::Pass);
    assert!(
        frame.commit_first,
        "PageDown probe 要要求 adapter 先 commit"
    );
    assert_eq!(frame.preedit(), "ㄨㄛ");
    assert_eq!(frame.handled(), Some(false));

    let bad = HostFrame {
        action: HostAction::Consume,
        ..*frame
    };
    assert!(bad.validate().is_err(), "commit_first 只能搭配 action=pass");
}

#[test]
fn request_snapshot_round_trips() {
    let request: Request = round_trip("request_snapshot.json");
    assert_eq!(request, Request::Snapshot);
}

#[test]
fn request_commit_round_trips() {
    let request: Request = round_trip("request_commit.json");
    assert_eq!(request, Request::Commit);
}

#[test]
fn request_shutdown_round_trips() {
    let request: Request = round_trip("request_shutdown.json");
    assert_eq!(request, Request::Shutdown);
}

#[test]
fn request_unknown_is_captured_and_stays_unknown() {
    // 未知的 `op` 由 serde 的 `other` 收下；它會遺失原始 op 名稱，所以不比較
    // 序列化結果，只確認轉回去仍然是 `Unknown`，引擎才能回 `UnknownOp`。
    let request: Request = round_trip_typed_only("request_unknown.json");
    assert_eq!(request, Request::Unknown);

    let again = serde_json::to_string(&Request::Unknown).expect("Unknown 必須可序列化");
    let reparsed: Request = serde_json::from_str(&again).expect("序列化結果必須可解析");
    assert_eq!(reparsed, Request::Unknown);
}

/// 只做反序列化，不比較序列化結果。
fn round_trip_typed_only<T>(name: &str) -> T
where
    T: DeserializeOwned,
{
    serde_json::from_str(&read_fixture(name))
        .unwrap_or_else(|err| panic!("{name} 無法解析成協定型別: {err}"))
}

#[test]
fn response_ready_round_trips() {
    let response: Response = round_trip("response_ready.json");
    assert_eq!(
        response,
        Response::Ready {
            protocol: PROTOCOL_VERSION,
            engine: "ht-engine/0.1.0".into(),
            // fixture 是舊形狀，沒有 session；反序列化應補 1。
            session: 1,
            bindings: Default::default(),
        }
    );
}

#[test]
fn response_state_minimal_accepts_version_one_shape() {
    let response: Response = round_trip("response_state_minimal.json");
    assert_eq!(
        response,
        Response::State {
            committed: String::new(),
            preedit: "我".into(),
            cursor: 1,
            candidates: vec!["我".into()],
            // v1 沒有的欄位在 v2 型別下必須拿到預設值。
            details: vec![],
            segments: vec![],
            highlighted: 0,
            cursor_rune: 0,
            suggestion: None,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: None,
            menu: None,
            output_simplified: None,
        }
    );
}

#[test]
fn response_state_v2_round_trips_all_new_fields() {
    let response: Response = round_trip("response_state_v2.json");
    assert_eq!(
        response,
        Response::State {
            committed: String::new(),
            preedit: "ㄨㄛˇ".into(),
            cursor: 3,
            candidates: vec!["我".into(), "窩".into()],
            // v3 欄位在 v2 fixture 下取預設值。
            details: vec![],
            segments: vec![],
            highlighted: 0,
            cursor_rune: 3,
            suggestion: Some("ˇ".into()),
            label: Some("常用字".into()),
            navigating: true,
            rows: 0,
            columns: 0,
            handled: None,
            menu: None,
            output_simplified: None,
        }
    );
    match response {
        Response::State {
            cursor,
            cursor_rune,
            candidates,
            ..
        } => {
            // 文件承諾兩者同值；v2 沒有結構化候選欄位。
            assert_eq!(cursor_rune, cursor);
            assert_eq!(candidates, ["我", "窩"]);
        }
        other => panic!("應是 State，得到 {other:?}"),
    }
}

#[test]
fn response_state_v3_round_trips_structured_fields() {
    let response: Response = round_trip("response_state_v3.json");
    match response {
        Response::State {
            candidates,
            details,
            segments,
            highlighted,
            ..
        } => {
            // wrapper 唯一的假設：details 與 candidates 同長、同序。
            assert_eq!(details.len(), candidates.len());
            assert_eq!(details[0].reading, "ㄨㄛˇ");
            assert_eq!(details[0].source, CandidateSource::Lexicon);
            assert_eq!(details[0].cost, 12);
            assert!(!details[0].learned, "lexicon 不帶 learned 鍵");

            assert_eq!(details[1].reading, "ㄨㄛ");
            assert_eq!(details[1].source, CandidateSource::Personal);
            assert_eq!(details[1].cost, -3, "成本是帶號整數，越小越優先");
            assert!(details[1].learned);

            assert_eq!(segments.len(), 1);
            assert_eq!((segments[0].start, segments[0].end), (0, 3));
            assert_eq!(segments[0].mode, "zhuyin");
            assert_eq!(segments[0].script, "bopomofo");
            assert_eq!(highlighted, 1);
        }
        other => panic!("應是 State，得到 {other:?}"),
    }
}

#[test]
fn response_state_v3_pos_round_trips() {
    let response: Response = round_trip("response_state_v3_pos.json");
    match response {
        Response::State {
            candidates,
            details,
            cursor_rune,
            ..
        } => {
            assert_eq!(details.len(), candidates.len());
            assert_eq!(details[0].pos.as_deref(), Some("名詞,普通名詞,一般,*"));
            assert_eq!(details[1].pos.as_deref(), Some("名詞,固有名詞,地域,一般"));
            assert_eq!(cursor_rune, 3);
        }
        other => panic!("應是 State，得到 {other:?}"),
    }
}

#[test]
fn response_committed_round_trips() {
    let response: Response = round_trip("response_committed.json");
    assert_eq!(
        response,
        Response::Committed {
            text: "我".into(),
            post_state: None,
        }
    );
}

#[test]
fn response_state_v5_round_trips_committed_and_handled() {
    let response: Response = round_trip("response_state_v5.json");
    match response {
        Response::State {
            committed,
            preedit,
            handled,
            ..
        } => {
            assert_eq!(committed, "我");
            assert_eq!(preedit, "");
            assert_eq!(handled, Some(true));
        }
        other => panic!("應是 State，得到 {other:?}"),
    }
}

/// v6 請求訊框：`id` 與 `op` 並存，往返後 id 不變。
#[test]
fn request_key_v6_round_trips_with_id() {
    let envelope: RequestEnvelope = round_trip("request_key_v6.json");
    assert_eq!(envelope.id, 7);
    assert_eq!(
        envelope.request,
        Request::Key {
            key: Key::new(KeyCode::Char('ㄇ'), Some('ㄇ'), false),
        }
    );
}

/// v6 回應訊框：引擎原樣回帶請求的 `id`。
#[test]
fn response_state_v6_round_trips_with_echoed_id() {
    let envelope: ResponseEnvelope = round_trip("response_state_v6.json");
    assert_eq!(envelope.id, 7, "回應的 id 要與請求相同");
    match envelope.response {
        Response::State {
            preedit,
            candidates,
            handled,
            ..
        } => {
            assert_eq!(preedit, "ㄨㄛˇ");
            assert_eq!(candidates, ["我", "窩"]);
            assert_eq!(handled, Some(true));
        }
        other => panic!("應是 State，得到 {other:?}"),
    }
}

#[test]
fn response_committed_v5_round_trips_post_state() {
    let response: Response = round_trip("response_committed_v5.json");
    let Response::Committed { text, post_state } = response else {
        panic!("應是 Committed");
    };
    assert_eq!(text, "我");
    let Some(post_state) = post_state else {
        panic!("v5 的 Committed 一定要帶 post_state");
    };
    let Response::State {
        committed,
        preedit,
        handled,
        ..
    } = *post_state
    else {
        panic!("post_state 應是 State");
    };
    assert_eq!(committed, "我");
    assert_eq!(preedit, "");
    assert_eq!(handled, Some(true));
}

#[test]
fn response_error_round_trips() {
    let response: Response = round_trip("response_error.json");
    assert_eq!(
        response,
        Response::Error {
            code: ErrorCode::BadFrame,
            message: "JSON 解碼失敗".into(),
        }
    );
}

#[test]
fn fixtures_use_current_protocol_version() {
    let hello: Request = round_trip_typed_only("request_hello.json");
    match hello {
        Request::Hello { protocol, .. } => assert_eq!(protocol, PROTOCOL_VERSION),
        other => panic!("request_hello.json 應是 Hello，得到 {other:?}"),
    }

    let ready: Response = round_trip_typed_only("response_ready.json");
    match ready {
        Response::Ready { protocol, .. } => assert_eq!(protocol, PROTOCOL_VERSION),
        other => panic!("response_ready.json 應是 Ready，得到 {other:?}"),
    }
}

#[test]
fn protocol_version_matches_docs() {
    assert_eq!(
        PROTOCOL_VERSION,
        doc_declared_version(),
        "PROTOCOL_VERSION 與 docs/proto.md 的宣告不一致"
    );
    assert!(
        PROTO_DOC.contains(&format!("（v{PROTOCOL_VERSION}，凍結）")),
        "docs/proto.md 的標題版本號沒跟著 PROTOCOL_VERSION 更新"
    );
    assert!(
        PROTO_DOC.contains(&format!("| {PROTOCOL_VERSION} |")),
        "docs/proto.md 的變更記錄缺 v{PROTOCOL_VERSION} 這一列"
    );
}
