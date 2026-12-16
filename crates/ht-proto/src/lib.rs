//! 引擎與 wrapper 之間的協定。長度前綴 + JSON，跨行程且可除錯。
//!
//! 訊框是 4-byte 小端長度前綴加上 JSON 內容；請求與回應都是列舉，以 `op`
//! 欄位區分。回應一律是完整快照，wrapper 不需要自己保存組字狀態。

pub mod frame;
pub mod host;
pub mod message;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use frame::{DEFAULT_MAX_FRAME, HEADER_LEN, MAX_FRAME_LIMIT};
pub use host::{
    FieldClass, FocusObs, HostAction, HostEvent, HostFrame, HostKey, KeySource, Modifiers,
    NamedKey, ShiftSide,
};
pub use ht_core::candidate;
pub use ht_core::candidate::CandidateSource;
pub use ht_core::candidate_layout;
pub use ht_core::{Key, KeyCode, Lang, Mode, Snapshot};
pub use message::{read_message, read_payload, write_message, FrameReader};

/// 協定版本。握手時兩邊的版本必須相同。
///
/// 版本 2 在 [`Response::State`] 加上 `cursor_rune`、`suggestion`、`label` 與
/// `navigating`。版本 3 再加上 `details`、`segments` 與 `highlighted`。這些
/// 欄位都有預設值，舊 wrapper 讀到的 JSON 形狀只多不減，但握手版本一定要是
/// [`PROTOCOL_VERSION`]，不能靜默接受舊版本。
///
/// 版本 4 是不相容變更：`ErrorCode` 新增 `NotHandshaked` 與 `Ownership`，
/// 舊 TSF 的 serde 沒有 catch-all，收到新錯誤碼會解析失敗；`Shutdown` 改回
/// 空快照（仍是 [`Response::State`]，保留 `rows`／`columns`，不帶組字與候選）。
/// 因此握手必須明確拒絕版本 3 的舊引擎／舊 wrapper。
///
/// 版本 5 把「這一鍵有沒有被吃掉」與「這次送出什麼」變成權威欄位：
/// [`Response::State`] 新增 `committed`（沒有送出時省略），`handled` 由引擎
/// 一律明確填 `Some(true)`／`Some(false)`，不再留給外殼用 preedit 推斷；
/// [`Response::Committed`] 新增 `post_state`，直接帶 commit 後的完整 `State`。
/// 舊 wrapper 忽略未知欄位即可解析，但握手仍只接受版本 5。
///
/// 版本 6 把「逾時」與「斷線」解耦：請求與回應多了 `id`（見
/// [`RequestEnvelope`]／[`ResponseEnvelope`]）。外殼幫每個請求配一個單調遞增的
/// `id`，引擎在所有回應（含 Error、Acknowledged、Ready、State、Committed）
/// 原樣回傳同一個 `id`；外殼據此丟棄遲到的回應，不再把舊回應當成新請求的
/// 答案。逾時於是只需要放棄等這一鍵，不必關連線重開 session。
///
/// 版本 7 是不相容變更：刪除 `restore` op。使用者決定不做 crash 後的組字
/// 恢復：引擎重連時外殼把目前的組字 commit 給應用程式再清空（與失焦同一
/// 語意），之後的按鍵從新 session 開始。舊外殼送的 `restore` 訊框由
/// [`Request::Unknown`] 接住並回 `UnknownOp`。
///
/// 版本 8 新增 host frontend 協定：`host` op 帶原始 [`HostEvent`]（按鍵、
/// keyup、probe、焦點、候選點選、停頓、切換、組字終止／改寫），回應是
/// [`Response::Host`]（[`HostFrame`]：action／committed／revision／english
/// 與既有的 `Response::State`）。host wire 型別搬到這個共用下層，避免
/// `ht-proto` ↔ `ht-engine` 循環依賴。同時恢復舊 wrapper 的 `toggle` op
/// （委派到 HostSession 切換中英）。握手只接受版本 8。
///
/// 0c adapter 的擴充 op（見 [`Request`]）自版本 3 起提供：新 op
/// 都是獨立 variant，既有 hello／key／toggle／snapshot／commit 的 JSON 形狀
/// 完全不變；不認識新 op 的舊引擎由 [`Request::Unknown`] 收下並回 `UnknownOp`。
pub const PROTOCOL_VERSION: u32 = 8;

/// `literal` op 一次最多附加的位元組數；超過由引擎回 `ok=false`。
pub const MAX_LITERAL_BYTES: usize = 256;

/// 一個候選的結構化資訊。
///
/// 與 [`Response::State`] 的 `candidates` **等長、同序**：`details[i]` 描述的
/// 就是 `candidates[i]`。wrapper 唯一的假設是這個對齊關係，不要自行重排。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateDetail {
    /// 讀音。注音為ㄅㄆㄇ，日文為平假名。
    pub reading: String,
    /// 候選來源。
    pub source: CandidateSource,
    /// 路徑成本，**越小越優先**。沿用 MeCab 的整數成本，不是機率。
    ///
    /// 只供除錯與排序說明；候選順序已由核心決定。
    pub cost: i32,
    /// 是否來自學習結果；`source == personal` 時為 `true`，其餘省略。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub learned: bool,
    /// 詞性名稱，來自日文 pack 的 POS 表；沒有詞性時省略。
    ///
    /// 注音候選沒有詞性，這個欄位一定是 `None`。名稱由共用表查出，候選本身
    /// 只保存 POS id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<String>,
    /// 候選的選字鍵標籤；所有來源都由核心填好。
    ///
    /// 舊引擎沒有這個欄位時，外殼依候選位置自行編號。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// 候選的顯示附註；所有來源都由核心填好。
    ///
    /// 舊引擎沒有這個欄位時，外殼退回 `reading`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 開啟中的符號／表情選單狀態。
///
/// `candidates`、`highlighted`、`rows`、`columns` 照一般候選攜帶選單項目；
/// 這一組欄位只描述選單種類與分頁列。沒有開選單時 [`Response::State::menu`]
/// 省略，舊 wrapper 看到的形狀不變。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuState {
    /// 選單種類：`symbols` 或 `emoji`。
    pub kind: String,
    /// 顯示在分頁列上方的標題；沒有標題時為空字串。
    #[serde(default)]
    pub title: String,
    /// 分頁名稱，順序即顯示順序。
    #[serde(default)]
    pub tabs: Vec<String>,
    /// 目前分頁索引，從 0 起算。
    #[serde(default)]
    pub tab: usize,
}

/// 組字片段，位移一律以 **rune**（Unicode scalar value）計算。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentInfo {
    /// 片段起點（含），rune 位移。
    pub start: usize,
    /// 片段終點（不含），rune 位移。
    pub end: usize,
    /// 這個片段的輸入模式：`zhuyin`、`japanese`、`english` 或 `mixed`。
    pub mode: String,
    /// 書寫系統：`bopomofo`、`kana`、`han`、`latin`、`digit`、`symbol`、
    /// `mixed` 或 `other`。
    pub script: String,
}

/// 引擎健康狀態，對應 0c `Reply.Info`。
///
/// `health`、`apply_settings` 與 `drain` 都回報這個結構。各欄位都有預設值，
/// 舊引擎只回 `ok` 時也能解成全預設。字形開關在這裡是「目前 session 的值」與
/// 能力旗標 [`HealthInfo::capabilities`] 的 `output_simplified_live`；
/// [`Response::State`] 另帶每次回覆的權威值，外殼以 State 為準、缺席時退回
/// 這裡的 `output_simplified`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthInfo {
    /// 是否正在更新交接。0c 收到 `true` 會準備重連新版引擎。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draining: bool,
    /// 目前連線數。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub connections: usize,
    /// 距離最近一次按鍵的秒數；尚未收到按鍵時省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_seconds: Option<u64>,
    /// session 總數。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sessions: usize,
    /// 正在組字的 session 數。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub composing: usize,
    /// 引擎行程 id；僅供診斷。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 目前是否輸出簡體字。T1a 的 `learn_simplified()` 從這裡讀值。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_simplified: bool,
    /// 目前 session 的英文詞表詞數；原型詞表約 104 詞。
    ///
    /// 安裝後 smoke 用它確認引擎真的載入 `english/words.bin`，而不是退回原型。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub english_words: usize,
    /// 引擎是否支援清除學習紀錄（0c `personal_reset`）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal_reset: bool,
    /// 啟動時的中英模式：`english` 或 `zhuyin`。外殼據此決定開機是否直接英文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_mode: Option<String>,
    /// 其他能力旗標；0c 以 `info[name] == "true"` 判定是否支援。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capabilities: BTreeMap<String, bool>,
    /// 最近一次超過 200ms 的請求 op；沒有慢請求時省略。
    ///
    /// 實機回報變慢時，`doctor` 與 TSF 的 `tsf.log` 直接讀這個欄位，
    /// 不必回頭翻引擎 log。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slow_op: Option<String>,
    /// 上面那個慢請求的耗時（毫秒）；沒有慢請求時省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slow_ms: Option<u64>,
    /// 上面那個慢請求的線路 JSON 長度（位元組）；沒有慢請求時省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slow_input_len: Option<usize>,
    /// 快捷鍵綁定：action → 正規化 chord，例如 `"symbol_menu": "ctrl+alt+;"`。
    ///
    /// 舊客戶端沒有這個欄位也能運作；外殼只比對字串，不自行決定行為。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, String>,
    /// 設定套用版次；每次成功熱重載 +1。舊引擎沒有時為 0。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub settings_revision: u64,
    /// 最近一次熱重載失敗的原因；成功後清空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<String>,
}

impl HealthInfo {
    /// 轉成 0c 的 `info` map（值一律是字串，`true`/`false` 或數字）。
    ///
    /// 0c 的外殼與 T1a 的 `learn_simplified()` 都讀這個形狀，所以和能力判斷
    /// 有關的欄位在這裡統一輸出；新增欄位只會多 key，不會改既有 key。
    pub fn as_info(&self) -> BTreeMap<String, String> {
        let mut info = BTreeMap::new();
        info.insert("draining".to_string(), self.draining.to_string());
        info.insert("connections".to_string(), self.connections.to_string());
        if let Some(seconds) = self.idle_seconds {
            info.insert("idle_seconds".to_string(), seconds.to_string());
        }
        info.insert("sessions".to_string(), self.sessions.to_string());
        info.insert("composing".to_string(), self.composing.to_string());
        info.insert("english_words".to_string(), self.english_words.to_string());
        if let Some(pid) = self.pid {
            info.insert("pid".to_string(), pid.to_string());
        }
        info.insert("settings_deferred_apply".to_string(), "false".to_string());
        if let Some(mode) = &self.start_mode {
            info.insert("start_mode".to_string(), mode.clone());
            info.insert(
                "initial_mode".to_string(),
                if mode == "english" {
                    "english"
                } else {
                    "zhuyin"
                }
                .to_string(),
            );
        }
        if self.personal_reset {
            info.insert("personal_reset".to_string(), "true".to_string());
        }
        if self.output_simplified {
            info.insert("output_simplified".to_string(), "true".to_string());
        }
        // 慢請求診斷：TSF 的 health 處理與 doctor 都從 info map 讀這些 key。
        if let Some(op) = &self.last_slow_op {
            info.insert("last_slow_op".to_string(), op.clone());
        }
        if let Some(ms) = self.last_slow_ms {
            info.insert("last_slow_ms".to_string(), ms.to_string());
        }
        if let Some(len) = self.last_slow_input_len {
            info.insert("last_slow_input_len".to_string(), len.to_string());
        }
        if self.settings_revision != 0 {
            info.insert(
                "settings_revision".to_string(),
                self.settings_revision.to_string(),
            );
        }
        if let Some(error) = &self.settings_error {
            info.insert("settings_error".to_string(), error.clone());
        }
        for (name, enabled) in &self.capabilities {
            info.insert(name.clone(), enabled.to_string());
        }
        info
    }
}

/// `vocab` 指令的回報。
///
/// 0c 的 `VocabResponse` 欄位很多且仍會變動。T3 只固定成功旗標與存檔提示，
/// 其餘交給 `raw` 原樣攜帶，等 T6 接手自訂詞管理時再展開。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VocabInfo {
    /// 指令是否成功（0c `VocabResponse.ok`）。
    #[serde(default)]
    pub ok: bool,
    /// 是否改了詞彙資料，宿主要存檔。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed: bool,
    /// 指令層級的錯誤訊息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 引擎回傳的完整 JSON。T6 之前不解釋內容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

/// 引擎端回報的錯誤種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 握手的協定版本與 [`PROTOCOL_VERSION`] 不同。
    VersionMismatch,
    /// JSON 內容無法解碼，或缺少必要欄位。
    BadFrame,
    /// 訊框超過長度上限。
    FrameTooLarge,
    /// `op` 不是引擎認得的操作。
    UnknownOp,
    /// 引擎認得這個 op，但目前的版本還沒實作。
    ///
    /// 0c adapter 的 `vocab` 在 T6 接手前回這個，讓外殼能區分「協定不認識」
    /// 與「尚未支援」。
    #[serde(rename = "unsupported")]
    Unsupported,
    /// 引擎內部狀態不允許這個請求。
    Internal,
    /// 這條連線還沒完成握手，請求被拒絕。
    ///
    /// 外殼收到時要重新握手一次；這不是引擎故障，不該進重啟等待。
    NotHandshaked,
    /// session 不存在，或不屬於這條連線。
    ///
    /// 外殼收到時丟掉記住的 session id，下一次按鍵重新握手即可。
    Ownership,
}

/// wrapper 送給引擎的請求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// 握手，確認版本與客戶端身分。
    Hello { protocol: u32, client: String },
    /// 送出一個按鍵。
    Key { key: Key },
    /// 把 `text` 原樣接在目前組字後面，不進英文詞表、不產生候選或 suggestion。
    ///
    /// 英文模式與 Shift＋可列印鍵走這條路；沒有組字時也會開一段新的組字。
    Literal {
        /// 要附加的字面文字；上限是 [`MAX_LITERAL_BYTES`]。
        text: String,
        /// 0c 信封帶來的 session id；引擎以連線目前的 session 為準。
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        session: u64,
    },
    /// host frontend 事件：原始按鍵與非按鍵事件，由引擎的 `HostSession`
    /// 決定路由與畫面，回應是 [`Response::Host`]。
    Host {
        /// 要處理的事件（wire 形狀見 [`HostEvent`]）。
        event: HostEvent,
    },
    /// 舊 wrapper 的中英切換 op；委派到 HostSession 切換模式並回目前狀態。
    Toggle,
    /// 取得目前組字狀態。
    Snapshot,
    /// 送出目前的組字結果。
    Commit,
    /// 候選窗點選：直接套用第 `index` 個候選（從 0 起算）。
    ///
    /// 與數字鍵選字走同一條核心路徑；省略 `index` 時視為 0。
    Select {
        #[serde(default)]
        index: usize,
    },
    /// 要求引擎結束行程。
    Shutdown,

    // ---- 以下是 0c adapter 需要的擴充 op，自協定版本 3 起提供，v4 沿用。 ----
    // 每個欄位都有 #[serde(default)]，舊 DLL 省略欄位或引擎還沒支援時都能
    // 序列化／反序列化；T1a 送出的精簡 JSON（只帶 on 等）也收得下。
    /// 0c `ping`：最簡易的存活檢查。引擎回 [`Response::Acknowledged`]。
    Ping,
    /// 閒置觸發：外殼計時器確認使用者停頓後送出，讓ライブ変換立刻完成這次轉換。
    ///
    /// 引擎對目前 session 呼叫 `ja_live_idle()`，回傳與 `key` 相同的
    /// [`Response::State`]。沒有日文組字時是便宜的 no-op，直接回目前快照。
    /// `session` 沿用 0c 信封的欄位；引擎以連線目前的 session 為準。
    Idle {
        /// 0c 信封帶來的 session id；省略代表 0。
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        session: u64,
    },
    /// 0c `health`：查版本與狀態，不含文字。引擎回 [`Response::Health`]。
    Health,
    /// 0c `apply_settings`：等所有輸入框組字完成後再套用設定。
    ///
    /// T4／T6 才會真的延遲套用；T3 階段只保證協定能收發，引擎回
    /// [`Response::Health`] 讓外殼知道已收到。
    ApplySettings {
        /// 要套用的設定，鍵值對原樣攜帶，引擎目前不解讀。
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        settings: BTreeMap<String, String>,
    },
    /// 0c `drain`：更新交接。沒有組字時存檔並退出，外殼重連新版引擎。
    ///
    /// 真正動作在 T4；此處只定義訊息。
    Drain,
    /// 0c `vocab`：自訂詞彙管理指令，不需要 session。
    ///
    /// 真正的詞彙操作在 T6；此處保留完整指令讓上層原樣送到引擎。
    Vocab {
        /// 指令名稱，例如 `add`、`status`、`learned-undo`。
        #[serde(default, skip_serializing_if = "String::is_empty")]
        directive: String,
        /// 0c 信封的 `vocab` 物件，T6 之前不解釋。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vocab: Option<serde_json::Value>,
    },
    /// 0c `reset_personal`：清空個人學習紀錄並立刻存檔。
    ///
    /// 真正動作在 T4；此處只定義訊息。
    ResetPersonal,
    /// 0c `close`：關閉一個 session。
    ///
    /// session 歸屬檢查在 T4；此處只定義訊息。
    Close {
        /// 要關閉的 session id；省略代表 0。
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        session: u64,
    },
    /// 0c `handle` 的 `output_simplified` 請求：開關輸出簡體字。
    ///
    /// 引擎把它設成目前 session 的執行期旗標；轉換發生在 commit，組字中的
    /// 預覽仍是繁體。轉換器缺席時這個請求不會開啟功能。
    OutputSimplified {
        /// `true` 為輸出簡體。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        on: bool,
    },
    /// 引擎不認得的操作。由 serde 的 `other` 收下，讓引擎可以回
    /// [`ErrorCode::UnknownOp`] 而不是直接斷線。
    #[serde(other)]
    Unknown,
}

impl Request {
    /// ST-11：請求不變量（literal 長度上限、hello 版本）。
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Literal { text, .. } if text.len() > MAX_LITERAL_BYTES => {
                Err(format!("literal 超過 {MAX_LITERAL_BYTES} bytes"))
            }
            Self::Hello { protocol, .. } if *protocol != PROTOCOL_VERSION => {
                Err(format!("protocol {protocol} != {PROTOCOL_VERSION}"))
            }
            _ => Ok(()),
        }
    }

    /// 未完成握手時，這個請求是否仍要處理。
    ///
    /// 只有握手本身、存活檢查、健康檢查與未知 op 可以在握手前進來；未知 op
    /// 回 [`ErrorCode::UnknownOp`]，外殼才分得出「協定不認識」與「還沒握手」。
    pub fn requires_hello(&self) -> bool {
        !matches!(
            self,
            Request::Hello { .. } | Request::Ping | Request::Health | Request::Unknown
        )
    }
}

/// 引擎回給 wrapper 的結果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    /// 握手成功，附上引擎識別字串與這條連線拿到的 session id。
    ///
    /// `session` 由引擎在 `Hello` 配置，adapter 記住後用在同一連線的 `Close`，
    /// 避免第二條以後的連線仍送 `session = 1` 而被歸屬檢查拒絕。舊引擎的 Ready
    /// 沒有這個欄位，反序列化時用 [`default_ready_session`] 補 1，與 T1a 原本
    /// 寫死 1 的行為一致。
    Ready {
        /// 協定版本。
        protocol: u32,
        /// 引擎識別字串。
        engine: String,
        /// 這條連線的 session id；舊訊框缺省時為 1。
        #[serde(default = "default_ready_session")]
        session: u64,
        /// 快捷鍵綁定：action → 正規化 chord。舊引擎沒有時為空表。
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        bindings: BTreeMap<String, String>,
    },
    /// 目前的完整組字快照。`cursor` 單位是字元（Unicode scalar value）。
    ///
    /// 版本 2 起多了 `cursor_rune`、`suggestion`、`label` 與 `navigating`；
    /// 版本 3 起多了 `details`、`segments` 與 `highlighted`。空值時不寫進
    /// JSON，舊 wrapper 看到的形狀與前一版相同。
    ///
    /// `cursor` 只為相容而留，權威值是 `cursor_rune`。
    State {
        /// 這次回覆送出的文字；沒有送出時省略。
        ///
        /// 一般按鍵、候選開窗、Idle 都是空字串；直接 commit 的請求（例如
        /// 一次插入的候選）會把送出的文字放在這裡，並搭配 `handled =
        /// Some(true)`。外殼不得再用 preedit 的變化猜有沒有送出。
        #[serde(default, skip_serializing_if = "String::is_empty")]
        committed: String,
        preedit: String,
        cursor: usize,
        /// 候選字面，順序即顯示順序。
        candidates: Vec<String>,
        /// 與 `candidates` 等長、同序的結構化資訊。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        details: Vec<CandidateDetail>,
        /// 組字片段，依序涵蓋整段 `preedit`。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        segments: Vec<SegmentInfo>,
        /// 目前高亮的候選索引；0 時省略。
        #[serde(default, skip_serializing_if = "is_zero")]
        highlighted: usize,
        /// 游標的 rune 位置；與 `cursor` 同值，供需要 rune 位移的外殼使用。
        #[serde(default, skip_serializing_if = "is_zero")]
        cursor_rune: usize,
        /// Tab 會接受的補全尾綴。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion: Option<String>,
        /// 目前高亮候選的顯示原因。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// 是否已進入明確的候選選取模式。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        navigating: bool,
        /// 候選窗一頁幾列；0 時省略。
        ///
        /// 舊引擎沒有這個欄位，外殼預設十列。
        #[serde(default, skip_serializing_if = "is_zero")]
        rows: usize,
        /// 候選窗一列幾項；0 時省略。
        ///
        /// 舊引擎沒有這個欄位，外殼預設單欄。
        #[serde(default, skip_serializing_if = "is_zero")]
        columns: usize,
        /// 引擎是否真的處理了這次請求。
        ///
        /// `Some(true)` 表示引擎吃掉這個請求（包含刪到空組字、Enter、Idle
        /// 有套用等）；`Some(false)` 表示請外殼把請求轉送給應用程式（例如
        /// 候選 index 越界、Alt 快捷鍵沒命中）；`None` 只保留給版本 5 以前
        /// 的舊引擎，新引擎的每個 `State` 都必須明確填值。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handled: Option<bool>,
        /// 開啟中的符號／表情選單；沒有開選單時省略。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        menu: Option<MenuState>,
        /// 這條 session 目前的字形開關（是否輸出簡體字）。
        ///
        /// 舊引擎沒有這個欄位，反序列化時是 `None`，外殼退回 health 的值。
        /// 新引擎一定送目前值；`Some(false)` 與「沒送」在線上有區別。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_simplified: Option<bool>,
    },
    /// host frontend 的結果：adapter 要做的事與要畫的畫面。
    Host {
        /// 決策與畫面（[`HostFrame`]）。
        frame: Box<HostFrame>,
    },
    /// 一次提交的結果。
    Committed {
        /// 這次送出的文字。
        text: String,
        /// commit 之後的完整 [`Response::State`]。
        ///
        /// 版本 5 起由引擎直接填好；外殼不得自己從舊畫面推導 post_state。
        /// 舊引擎沒有這個欄位時是 `None`，外殼只能退回舊行為。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_state: Option<Box<Response>>,
    },
    /// 請求被拒絕或處理失敗。
    Error { code: ErrorCode, message: String },

    /// `ping`、`close`、`reset_personal` 的成功回報。
    ///
    /// 0c 的 Reply 一律有 `ok: true`；外殼那一刻不在意內容，所以這裡只帶
    /// 可選的 session id。
    Acknowledged {
        /// 適用時回傳 session id；省略代表 0。
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        session: u64,
    },
    /// `health`、`apply_settings`、`drain` 的回報。
    ///
    /// T1a 的 `response_to_reply()` 會把 `info` 攤成 0c 的 `info` map，
    /// `learn_simplified()` 再從 `output_simplified` 讀字形開關。
    Health {
        /// 各項健康資訊，欄位都有預設值。
        #[serde(default)]
        info: HealthInfo,
    },
    /// `vocab` 的回報。
    Vocab {
        /// 詞彙指令結果；T6 之前只固定 `ok`／`changed`。
        #[serde(default)]
        vocab: VocabInfo,
    },
}

/// 請求訊框：請求 `id` ＋請求本體。
///
/// 版本 6 起外殼幫每個請求配一個單調遞增的 `id`（從 1 開始），引擎在
/// [`ResponseEnvelope`] 原樣回傳。`Request` 是 `op` tag 的列舉，共用欄位
/// 無法直接加在每個 variant 上，所以用 envelope 承載 `id`；`#[serde(flatten)]`
/// 讓線格式與裸 [`Request`] 相同，只多一個 `id` 鍵。
///
/// 沒有 `id` 的舊訊框反序列化時 `id` 為 0；`id` 為 0 時不寫進 JSON，裸
/// [`Request`] 的線格式逐字不變。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    /// 請求 id：外殼配發、單調遞增的正整數；引擎原樣回傳。舊訊框為 0。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub id: u64,
    /// 破壞性 op 的管理權杖（SEC-2）：監督者產生、只給引擎子行程與
    /// `--stop`。一般輸入請求不帶；缺省時不寫進 JSON，線格式不變。
    /// 引擎只在 `shutdown`／`reset_personal`／`drain`／`apply_settings`
    /// 時核對，且仍要求同使用者、同 session。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_token: Option<String>,
    /// 請求本體。
    #[serde(flatten)]
    pub request: Request,
}

impl RequestEnvelope {
    /// 不帶權杖的 envelope。
    pub fn new(id: u64, request: Request) -> Self {
        Self {
            id,
            admin_token: None,
            request,
        }
    }
}

/// 回應訊框：請求 `id` ＋回應本體。
///
/// `id` 是引擎從 [`RequestEnvelope`] 原樣回帶的請求 id；外殼用它判斷這則
/// 回應是不是目前等待中的請求，遲到的舊回應依 `id` 丟棄。舊訊框或沒有請求
/// 背景的協定錯誤（[`ErrorCode::BadFrame`]、[`ErrorCode::FrameTooLarge`]）
/// 沒有 `id`，反序列化時為 0。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    /// 對應請求的 `id`；外殼原樣送來的值。沒有對應請求時為 0。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub id: u64,
    /// 回應本體。
    #[serde(flatten)]
    pub response: Response,
}

/// serde 的 `skip_serializing_if`：值為 0 時省略。
fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// `u64` 版的零值省略；session id 與 context id 用。
fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// 舊引擎 Ready 沒有 `session` 欄位時補 1，與 T1a 原本的固定值一致。
fn default_ready_session() -> u64 {
    1
}

impl Response {
    /// 建立一個錯誤回應。
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }

    /// 由核心快照建立 [`Response::State`]。
    ///
    /// 協定的 `cursor` 沿用版本 1 的定義：組字字串結尾的字元數。需要游標
    /// 真實位置的外殼用 `cursor_rune`，那才是權威值；目前核心的游標都在
    /// 結尾，兩者相同。
    ///
    /// 這是核心快照到線格式的唯一映射點。`details` 與 `candidates` 由同一個
    /// 向量產生，順序與長度必然一致；`segments` 的 byte 位移在這裡換成 rune。
    pub fn state(snapshot: ht_core::Snapshot) -> Self {
        Self::state_with_handled(snapshot, None)
    }

    /// 由核心快照建立 [`Response::State`]，並指定 `handled`。
    ///
    /// 新引擎一律傳 `Some(true)`／`Some(false)`；`None` 只保留給版本 5 以前
    /// 的舊引擎，新的外殼不再用 `preedit`／`candidates` 推斷。
    pub fn state_with_handled(snapshot: ht_core::Snapshot, handled: Option<bool>) -> Self {
        Self::state_with_committed(snapshot, handled, "")
    }

    /// 由核心快照建立 [`Response::State`]，並指定 `handled` 與這次送出的文字。
    ///
    /// `committed` 是空字串時不寫進 JSON；非空時代表這個 State 本身就是
    /// 一次直接送出（例如一次插入的候選），外殼要把它當 commit 處理。
    pub fn state_with_committed(
        snapshot: ht_core::Snapshot,
        handled: Option<bool>,
        committed: impl Into<String>,
    ) -> Self {
        let committed = committed.into();
        let ht_core::Snapshot {
            preedit,
            cursor_rune,
            segments,
            candidates,
            highlighted,
            suggestion,
            label,
            navigating,
            rows,
            columns,
            menu,
            ..
        } = snapshot;
        let cursor = preedit.chars().count();
        let candidate_count = candidates.len();
        let details: Vec<CandidateDetail> = candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| CandidateDetail {
                reading: candidate.reading.clone(),
                source: candidate.source,
                cost: candidate.cost,
                learned: candidate.source == CandidateSource::Personal,
                pos: candidate.pos_name().map(str::to_string),
                key: Some(ht_core::candidate::selection_key(index)),
                note: Some(candidate.display_note().to_string()),
            })
            .collect();
        debug_assert_eq!(
            details.len(),
            candidate_count,
            "details 必須與 candidates 同長"
        );
        let segments = segments
            .iter()
            .map(|segment| SegmentInfo {
                start: ht_core::output::rune_offset(&preedit, segment.start),
                end: ht_core::output::rune_offset(&preedit, segment.end),
                mode: segment.mode.wire_name().to_string(),
                script: segment.script.as_str().to_string(),
            })
            .collect();
        Self::State {
            committed,
            cursor,
            candidates: candidates
                .into_iter()
                .map(|candidate| candidate.surface)
                .collect(),
            details,
            segments,
            // ST-11：highlighted 夾在候選範圍內才上線。
            highlighted: highlighted.min(candidate_count.saturating_sub(1)),
            cursor_rune,
            suggestion,
            label,
            navigating,
            rows,
            columns,
            preedit,
            handled,
            menu: menu.map(|menu| MenuState {
                kind: menu.kind.as_str().to_string(),
                title: menu.title,
                tabs: menu.tabs,
                tab: menu.tab,
            }),
            // 核心快照不含字形開關；由引擎在回應前補上目前 session 的值。
            output_simplified: None,
        }
    }

    /// 建立一次提交的回應，並附上 commit 後的完整 State。
    ///
    /// `snapshot` 必須是呼叫 `commit()` 之後取得的快照；`post_state` 的
    /// `committed` 與 `handled` 也由這裡一起填好，外殼不需要自己推導。
    pub fn committed(text: impl Into<String>, snapshot: ht_core::Snapshot) -> Self {
        let text = text.into();
        let post_state = Self::state_with_committed(snapshot, Some(true), text.clone());
        Self::Committed {
            text,
            post_state: Some(Box::new(post_state)),
        }
    }

    /// ST-11：反序列化後的不變量驗證。`details` 空（舊引擎）或與
    /// `candidates` 等長；`highlighted` 在範圍內；游標與 segments 不超出
    /// preedit；menu tab 在分頁範圍內。違反回傳原因，不猜、不修正。
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::State {
                preedit,
                cursor,
                candidates,
                details,
                segments,
                highlighted,
                cursor_rune,
                menu,
                rows,
                columns,
                ..
            } => {
                if !details.is_empty() && details.len() != candidates.len() {
                    return Err(format!(
                        "details 長度 {} 與 candidates {} 不等",
                        details.len(),
                        candidates.len()
                    ));
                }
                if candidates.is_empty() {
                    if *highlighted != 0 {
                        return Err("無候選時 highlighted 必須為 0".into());
                    }
                } else if *highlighted >= candidates.len() {
                    return Err(format!(
                        "highlighted {highlighted} 超出候選數 {}",
                        candidates.len()
                    ));
                }
                let runes = preedit.chars().count();
                if *cursor_rune > runes || *cursor > runes {
                    return Err("cursor 超出 preedit".into());
                }
                let mut prev_end = 0usize;
                for segment in segments {
                    if segment.start > segment.end
                        || segment.end > runes
                        || segment.start < prev_end
                    {
                        return Err("segments 範圍不合法或重疊".into());
                    }
                    prev_end = segment.end;
                }
                if let Some(menu) = menu {
                    if !menu.tabs.is_empty() && menu.tab >= menu.tabs.len() {
                        return Err("menu tab 超出分頁範圍".into());
                    }
                }
                if *rows > 100 || *columns > 100 {
                    return Err("rows/columns 超出合理範圍".into());
                }
                Ok(())
            }
            Self::Host { frame } => frame.validate(),
            Self::Committed { post_state, .. } => {
                if let Some(state) = post_state {
                    if !matches!(**state, Self::State { .. }) {
                        return Err("post_state 必須是 State".into());
                    }
                    state.validate()
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }

    /// 補上這條 session 目前的字形開關。
    ///
    /// 影響 [`Response::State`] 與 [`Response::Committed::post_state`]；其他
    /// 回應原樣返回。`None` 保留「舊引擎沒回報」的語意，所以呼叫端只在確定
    /// 有能力時才設定。
    pub fn with_output_simplified(mut self, on: bool) -> Self {
        self.set_output_simplified(on);
        self
    }

    /// [`Self::with_output_simplified`] 的遞迴實作；`Committed.post_state`
    /// 也是外殼要直接套用的 State，字形開關必須一致。
    fn set_output_simplified(&mut self, on: bool) {
        match self {
            Self::State {
                output_simplified, ..
            } => *output_simplified = Some(on),
            Self::Host { frame } => frame.state.set_output_simplified(on),
            Self::Committed {
                post_state: Some(post_state),
                ..
            } => post_state.set_output_simplified(on),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_op_tag() {
        let text = serde_json::to_string(&Request::Snapshot).unwrap();
        assert_eq!(text, r#"{"op":"snapshot"}"#);

        let hello = Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "test".into(),
        };
        let text = serde_json::to_string(&hello).unwrap();
        assert_eq!(text, r#"{"op":"hello","protocol":8,"client":"test"}"#);
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), hello);
    }

    #[test]
    fn toggle_op_round_trips_as_legacy_compat() {
        let request: Request = serde_json::from_str(r#"{"op":"toggle"}"#).unwrap();
        assert_eq!(request, Request::Toggle);
        assert_eq!(
            serde_json::to_string(&Request::Toggle).unwrap(),
            r#"{"op":"toggle"}"#
        );
    }

    #[test]
    fn only_liveness_ops_skip_hello() {
        for request in [
            Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "test".into(),
            },
            Request::Ping,
            Request::Health,
            Request::Unknown,
        ] {
            assert!(!request.requires_hello(), "{request:?} 不該要求握手");
        }
        for request in [
            Request::Snapshot,
            Request::Commit,
            Request::Idle { session: 0 },
            Request::OutputSimplified { on: false },
            Request::Host {
                event: HostEvent::Idle,
            },
            Request::Toggle,
        ] {
            assert!(request.requires_hello(), "{request:?} 應要求握手");
        }
    }

    #[test]
    fn literal_uses_op_tag_and_carries_text() {
        let text = serde_json::to_string(&Request::Literal {
            text: "h".into(),
            session: 2,
        })
        .unwrap();
        assert_eq!(text, r#"{"op":"literal","text":"h","session":2}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&text).unwrap(),
            Request::Literal {
                text: "h".into(),
                session: 2
            }
        );
        let old = serde_json::from_str::<Request>(r#"{"op":"literal","text":"A"}"#).unwrap();
        assert_eq!(
            old,
            Request::Literal {
                text: "A".into(),
                session: 0
            }
        );
    }

    #[test]
    fn protocol_version_is_eight() {
        assert_eq!(
            PROTOCOL_VERSION, 8,
            "版本 8 新增 host op／HostFrame，並恢復舊 wrapper 的 toggle op；握手只接受 8"
        );
    }

    #[test]
    fn restore_op_is_unknown() {
        // restore op 已刪除：舊訊框由 Unknown 接住並回 UnknownOp，不會斷線。
        let request: Request =
            serde_json::from_str(r#"{"op":"restore","preedit":"你k","lane":"mixed"}"#).unwrap();
        assert_eq!(request, Request::Unknown);
    }

    #[test]
    fn key_round_trips() {
        for key in [
            Key::char('ㄇ', false),
            Key::new(KeyCode::Backspace, None, false),
        ] {
            let req = Request::Key { key };
            let text = serde_json::to_string(&req).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), req);
        }
    }

    #[test]
    fn key_uses_core_shape() {
        let text = serde_json::to_string(&Request::Key {
            key: Key::char('ㄇ', false),
        })
        .unwrap();
        assert_eq!(
            text,
            r#"{"op":"key","key":{"code":{"kind":"char","value":"ㄇ"},"text":"ㄇ","shift":false}}"#
        );
    }

    #[test]
    fn unknown_op_is_captured_instead_of_failing() {
        let req: Request = serde_json::from_str(r#"{"op":"teleport"}"#).unwrap();
        assert_eq!(req, Request::Unknown);
    }

    #[test]
    fn error_codes_are_snake_case() {
        let resp = Response::error(ErrorCode::VersionMismatch, "版本不符");
        let text = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            text,
            r#"{"op":"error","code":"version_mismatch","message":"版本不符"}"#
        );
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), resp);

        // T-16：外殼靠 code 分類，不能只看 message；新值同樣是 snake_case。
        for (code, name) in [
            (ErrorCode::NotHandshaked, "not_handshaked"),
            (ErrorCode::Ownership, "ownership"),
        ] {
            let text = serde_json::to_string(&Response::error(code, "x")).unwrap();
            assert_eq!(
                text,
                format!(r#"{{"op":"error","code":"{name}","message":"x"}}"#)
            );
            let parsed: Response = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed, Response::error(code, "x"));
        }
    }

    #[test]
    fn state_carries_committed_and_explicit_handled() {
        let filled =
            Response::state_with_committed(ht_core::Snapshot::from_preedit(""), Some(true), "我");
        let value = serde_json::to_value(&filled).unwrap();
        assert_eq!(value["committed"], "我");
        assert_eq!(value["handled"], true);

        let empty = Response::state_with_handled(ht_core::Snapshot::from_preedit("a"), Some(false));
        let value = serde_json::to_value(&empty).unwrap();
        assert!(
            value.get("committed").is_none(),
            "沒有送出時省略 committed：{value}"
        );
        assert_eq!(value["handled"], false, "handled 要明確回報");
    }

    #[test]
    fn committed_carries_post_state_with_committed_text() {
        let response = Response::committed("我", ht_core::Snapshot::from_preedit(""));
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["text"], "我");
        assert_eq!(value["post_state"]["op"], "state");
        assert_eq!(value["post_state"]["preedit"], "");
        assert_eq!(value["post_state"]["committed"], "我");
        assert_eq!(value["post_state"]["handled"], true);
        assert_eq!(
            serde_json::from_value::<Response>(value).unwrap(),
            response,
            "post_state 要能完整往返"
        );
    }

    #[test]
    fn state_omits_empty_optional_fields() {
        let resp = Response::state(ht_core::Snapshot::from_preedit("ㄇㄚ"));
        let text = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            text,
            r#"{"op":"state","preedit":"ㄇㄚ","cursor":2,"candidates":[],"cursor_rune":2}"#
        );
    }

    #[test]
    fn state_serializes_suggestion_label_and_navigating() {
        let snapshot = ht_core::Snapshot {
            suggestion: Some("ㄚ".into()),
            label: Some("common".into()),
            navigating: true,
            ..ht_core::Snapshot::from_preedit("ㄇ")
        };
        let text = serde_json::to_string(&Response::state(snapshot)).unwrap();
        assert_eq!(
            text,
            r#"{"op":"state","preedit":"ㄇ","cursor":1,"candidates":[],"cursor_rune":1,"suggestion":"ㄚ","label":"common","navigating":true}"#
        );
    }

    #[test]
    fn state_carries_output_simplified_only_when_known() {
        let state = Response::state(ht_core::Snapshot::default());
        let value = serde_json::to_value(&state).unwrap();
        assert!(
            value.get("output_simplified").is_none(),
            "沒有能力時不要送 false，舊外殼才分得出沒回報"
        );

        let state = state.with_output_simplified(true);
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(value["output_simplified"], true);

        // 舊訊框沒有這個欄位；反序列化要是 None，不是 false。
        let old: Response =
            serde_json::from_str(r#"{"op":"state","preedit":"","cursor":0,"candidates":[]}"#)
                .unwrap();
        let Response::State {
            output_simplified, ..
        } = old
        else {
            panic!("應收到 State");
        };
        assert_eq!(output_simplified, None);
    }

    #[test]
    fn state_accepts_version_one_shape() {
        let old = r#"{"op":"state","preedit":"我","cursor":1,"candidates":["我"]}"#;
        let resp: Response = serde_json::from_str(old).unwrap();
        assert_eq!(
            resp,
            Response::State {
                committed: String::new(),
                preedit: "我".into(),
                cursor: 1,
                candidates: vec!["我".into()],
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
    fn menu_state_round_trips_and_is_optional() {
        let snapshot = ht_core::Snapshot {
            menu: Some(ht_core::output::MenuState {
                kind: ht_core::output::MenuKind::Symbols,
                title: "標點 · Tab → 括號引號".into(),
                tabs: vec!["標點".into(), "括號引號".into()],
                tab: 1,
            }),
            candidates: vec![ht_core::Candidate::new(
                "，",
                "",
                0,
                ht_core::CandidateSource::Literal,
            )],
            ..ht_core::Snapshot::empty()
        };
        let response = Response::state(snapshot);
        let text = serde_json::to_string(&response).unwrap();
        assert!(text.contains(r#""menu":{"kind":"symbols""#), "{text}");
        assert!(text.contains(r#""tab":1"#), "{text}");
        let parsed: Response = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, response);
        let Response::State { menu, .. } = parsed else {
            panic!("應回 State");
        };
        let menu = menu.expect("menu 要保留");
        assert_eq!(menu.kind, "symbols");
        assert_eq!(menu.tabs, ["標點", "括號引號"]);
        assert_eq!(menu.tab, 1);

        // 沒有選單時不寫入 `menu`，舊 wrapper 的形狀不變。
        let plain = serde_json::to_string(&Response::state(ht_core::Snapshot::empty())).unwrap();
        assert!(!plain.contains("menu"), "{plain}");
    }

    #[test]
    fn state_omits_structure_when_snapshot_is_empty() {
        let text = serde_json::to_string(&Response::state(ht_core::Snapshot::empty())).unwrap();
        assert_eq!(
            text,
            r#"{"op":"state","preedit":"","cursor":0,"candidates":[]}"#
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for key in ["details", "segments", "highlighted", "menu"] {
            assert!(value.get(key).is_none(), "{key} 不應出現在空快照");
        }
    }

    #[test]
    fn state_details_align_with_candidate_list() {
        let candidates = vec![
            ht_core::candidate::Candidate::new(
                "我",
                "ㄨㄛˇ",
                12,
                ht_core::candidate::CandidateSource::Lexicon,
            ),
            ht_core::candidate::Candidate::new(
                "窩",
                "ㄨㄛ",
                -3,
                ht_core::candidate::CandidateSource::Personal,
            ),
        ];
        let snapshot = ht_core::Snapshot {
            candidates: candidates.clone(),
            highlighted: 1,
            ..ht_core::Snapshot::from_preedit("ㄨㄛˇ")
        };
        match Response::state(snapshot) {
            Response::State {
                candidates: surfaces,
                details,
                highlighted,
                ..
            } => {
                assert_eq!(surfaces, ["我", "窩"]);
                assert_eq!(
                    details.len(),
                    surfaces.len(),
                    "details 必須與 candidates 同長"
                );
                for (i, detail) in details.iter().enumerate() {
                    assert_eq!(
                        detail.reading, candidates[i].reading,
                        "details[{i}].reading"
                    );
                    assert_eq!(detail.source, candidates[i].source, "details[{i}].source");
                    assert_eq!(detail.cost, candidates[i].cost, "details[{i}].cost");
                    assert_eq!(
                        detail.key.as_deref(),
                        Some(ht_core::candidate::selection_key(i).as_str()),
                        "details[{i}].key"
                    );
                    assert_eq!(
                        detail.note.as_deref(),
                        Some(candidates[i].reading.as_str()),
                        "details[{i}].note"
                    );
                }
                assert!(!details[0].learned, "lexicon 不是學習結果");
                assert!(details[1].learned, "personal 就是學習結果");
                assert_eq!(highlighted, 1);
            }
            other => panic!("應是 State，得到 {other:?}"),
        }
    }

    #[test]
    fn state_maps_pos_id_to_name_and_omits_missing_pos() {
        let table = ht_core::candidate::PosTable::new(["名詞,普通名詞,一般,*", "動詞,自立,*,*"]);
        let candidates = vec![
            ht_core::candidate::Candidate::new(
                "今日",
                "きょう",
                15,
                ht_core::candidate::CandidateSource::Lexicon,
            )
            .with_pos(0, table),
            ht_core::candidate::Candidate::new(
                "我",
                "ㄨㄛˇ",
                12,
                ht_core::candidate::CandidateSource::Lexicon,
            ),
        ];
        let snapshot = ht_core::Snapshot {
            candidates,
            ..ht_core::Snapshot::from_preedit("きょう")
        };
        let text = serde_json::to_string(&Response::state(snapshot)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let details = value["details"].as_array().expect("details");
        assert_eq!(details[0]["pos"], "名詞,普通名詞,一般,*");
        assert!(
            details[1].get("pos").is_none(),
            "注音候選沒有詞性，不得輸出 pos"
        );
    }

    #[test]
    fn state_segments_cover_preedit_in_runes() {
        let preedit = "ㄨㄛˇabc";
        let snapshot = ht_core::Snapshot {
            segments: ht_core::segment::split(preedit),
            ..ht_core::Snapshot::from_preedit(preedit)
        };
        let segments = match Response::state(snapshot) {
            Response::State { segments, .. } => segments,
            other => panic!("應是 State，得到 {other:?}"),
        };
        // 核心給的是 UTF-8 byte 位移，線上一律換成 rune。
        assert_eq!(segments.len(), 2);
        assert_eq!((segments[0].start, segments[0].end), (0, 3));
        assert_eq!(segments[0].mode, "zhuyin");
        assert_eq!(segments[0].script, "bopomofo");
        assert_eq!((segments[1].start, segments[1].end), (3, 6));
        assert_eq!(segments[1].mode, "mixed");
        assert_eq!(segments[1].script, "latin");

        let mut at = 0;
        for segment in &segments {
            assert_eq!(segment.start, at, "片段必須相接");
            assert!(segment.end > segment.start, "片段不可為空");
            at = segment.end;
        }
        assert_eq!(at, preedit.chars().count(), "片段必須覆蓋整段 preedit");
    }

    #[test]
    fn state_accepts_version_two_shape_with_defaults() {
        let old = r#"{"op":"state","preedit":"ㄨㄛˇ","cursor":3,"candidates":["我","窩"],"cursor_rune":3,"suggestion":"ˇ","label":"常用字","navigating":true}"#;
        let resp: Response = serde_json::from_str(old).unwrap();
        match resp {
            Response::State {
                preedit,
                candidates,
                details,
                segments,
                highlighted,
                ..
            } => {
                assert_eq!(preedit, "ㄨㄛˇ");
                assert_eq!(candidates, ["我", "窩"]);
                assert!(details.is_empty(), "v2 形狀沒有 details");
                assert!(segments.is_empty(), "v2 形狀沒有 segments");
                assert_eq!(highlighted, 0);
            }
            other => panic!("應是 State，得到 {other:?}"),
        }
    }

    #[test]
    fn state_carries_candidate_surfaces() {
        let snapshot = ht_core::Snapshot {
            candidates: vec![
                ht_core::candidate::Candidate::new(
                    "我",
                    "ㄨㄛˇ",
                    1,
                    ht_core::candidate::CandidateSource::Lexicon,
                ),
                ht_core::candidate::Candidate::new(
                    "窩",
                    "ㄨㄛ",
                    2,
                    ht_core::candidate::CandidateSource::Lexicon,
                ),
            ],
            ..ht_core::Snapshot::from_preedit("ㄨㄛˇ")
        };
        match Response::state(snapshot) {
            Response::State {
                candidates,
                cursor,
                cursor_rune,
                ..
            } => {
                assert_eq!(candidates, ["我", "窩"]);
                assert_eq!(cursor, 3);
                assert_eq!(cursor_rune, 3);
            }
            other => panic!("應是 State，得到 {other:?}"),
        }
    }

    // ---- 0c adapter 擴充 op 的 wire 測試 ----

    #[test]
    fn extension_ops_use_snake_case_wire_names() {
        let cases: Vec<(Request, &str)> = vec![
            (Request::Ping, r#"{"op":"ping"}"#),
            (Request::Health, r#"{"op":"health"}"#),
            (Request::Drain, r#"{"op":"drain"}"#),
            (Request::ResetPersonal, r#"{"op":"reset_personal"}"#),
            (
                Request::ApplySettings {
                    settings: BTreeMap::new(),
                },
                r#"{"op":"apply_settings"}"#,
            ),
            (
                Request::ApplySettings {
                    settings: BTreeMap::from([("zh_simplified".into(), "true".into())]),
                },
                r#"{"op":"apply_settings","settings":{"zh_simplified":"true"}}"#,
            ),
            (
                Request::Vocab {
                    directive: "add".into(),
                    vocab: None,
                },
                r#"{"op":"vocab","directive":"add"}"#,
            ),
            (
                Request::Close { session: 7 },
                r#"{"op":"close","session":7}"#,
            ),
            (
                Request::OutputSimplified { on: true },
                r#"{"op":"output_simplified","on":true}"#,
            ),
            (Request::Select { index: 3 }, r#"{"op":"select","index":3}"#),
            (Request::Idle { session: 4 }, r#"{"op":"idle","session":4}"#),
        ];
        for (request, expected) in cases {
            let text = serde_json::to_string(&request).unwrap();
            assert_eq!(text, expected, "{request:?} 的 wire 名稱");
            assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        }
    }

    #[test]
    fn extension_ops_default_missing_fields() {
        let request: Request = serde_json::from_str(r#"{"op":"close"}"#).unwrap();
        assert_eq!(request, Request::Close { session: 0 });

        let request: Request = serde_json::from_str(r#"{"op":"select"}"#).unwrap();
        assert_eq!(request, Request::Select { index: 0 });

        let request: Request = serde_json::from_str(r#"{"op":"idle"}"#).unwrap();
        assert_eq!(request, Request::Idle { session: 0 });
    }

    #[test]
    fn select_keeps_index_and_ignores_session() {
        let raw = r#"{"op":"select","index":2,"session":7}"#;
        let request: Request = serde_json::from_str(raw).unwrap();
        assert_eq!(request, Request::Select { index: 2 });
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"op":"select","index":2}"#
        );
    }

    #[test]
    fn state_can_report_not_handled() {
        let response =
            Response::state_with_handled(ht_core::Snapshot::from_preedit("ㄇ"), Some(false));
        let text = serde_json::to_string(&response).unwrap();
        assert_eq!(
            text,
            r#"{"op":"state","preedit":"ㄇ","cursor":1,"candidates":[],"cursor_rune":1,"handled":false}"#
        );
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), response);
    }

    #[test]
    fn t1a_handle_request_shape_round_trips() {
        // T1a 的 to_ht_request() 會保留 req 的 type 欄位，只換 op；serde 預設
        // 忽略未知欄位，所以這些請求仍能解到新 variant。
        let raw = r#"{"type":"literal","text":"A","op":"literal"}"#;
        let request: Request = serde_json::from_str(raw).unwrap();
        assert_eq!(
            request,
            Request::Literal {
                text: "A".into(),
                session: 0,
            }
        );
    }

    #[test]
    fn vocab_keeps_raw_directive_from_t1a() {
        let raw = r#"{"op":"vocab","vocab":{"op":"status"}}"#;
        let request: Request = serde_json::from_str(raw).unwrap();
        let Request::Vocab { directive, vocab } = request else {
            panic!("應是 Vocab");
        };
        assert_eq!(directive, "");
        assert_eq!(vocab, Some(serde_json::json!({"op": "status"})));
    }

    #[test]
    fn unknown_op_still_captured_after_extension() {
        let request: Request = serde_json::from_str(r#"{"op":"teleport","x":1}"#).unwrap();
        assert_eq!(request, Request::Unknown);
        assert_eq!(
            serde_json::to_string(&Request::Unknown).unwrap(),
            r#"{"op":"unknown"}"#
        );
    }

    #[test]
    fn old_request_shapes_are_byte_identical() {
        // 平行建置時舊 DLL 送的訊框必須逐字不變；版本 6 的 id 只在非 0 時出現，
        // 不帶 id 的舊請求序列化後與版本 5 完全相同。
        assert_eq!(
            serde_json::to_string(&Request::Snapshot).unwrap(),
            r#"{"op":"snapshot"}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::Commit).unwrap(),
            r#"{"op":"commit"}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::Shutdown).unwrap(),
            r#"{"op":"shutdown"}"#
        );
        let hello = Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "old".into(),
        };
        assert_eq!(
            serde_json::to_string(&hello).unwrap(),
            r#"{"op":"hello","protocol":8,"client":"old"}"#
        );
    }

    #[test]
    fn health_info_feeds_t1a_output_simplified() {
        let info = HealthInfo {
            draining: true,
            connections: 2,
            idle_seconds: Some(9),
            sessions: 3,
            composing: 1,
            english_words: 80_000,
            pid: Some(42),
            output_simplified: true,
            personal_reset: true,
            start_mode: Some("english".to_string()),
            capabilities: BTreeMap::from([("japanese".into(), true)]),
            ..HealthInfo::default()
        };
        let info_map = info.as_info();
        // T1a 的 learn_simplified() 讀的就是這個 key 與值。
        assert_eq!(
            info_map.get("output_simplified").map(String::as_str),
            Some("true")
        );
        assert_eq!(info_map.get("draining").map(String::as_str), Some("true"));
        assert_eq!(info_map.get("connections").map(String::as_str), Some("2"));
        assert_eq!(info_map.get("idle_seconds").map(String::as_str), Some("9"));
        assert_eq!(info_map.get("sessions").map(String::as_str), Some("3"));
        assert_eq!(info_map.get("composing").map(String::as_str), Some("1"));
        assert_eq!(
            info_map.get("english_words").map(String::as_str),
            Some("80000")
        );
        assert_eq!(info_map.get("pid").map(String::as_str), Some("42"));
        assert_eq!(info_map.get("japanese").map(String::as_str), Some("true"));
        assert_eq!(
            info_map.get("settings_deferred_apply").map(String::as_str),
            Some("false")
        );

        let empty = HealthInfo::default().as_info();
        assert!(!empty.contains_key("output_simplified"));
        assert_eq!(
            empty.get("draining").map(String::as_str),
            Some("false"),
            "0c 的 health 一律回 draining key"
        );
    }

    #[test]
    fn health_info_reports_the_last_slow_request() {
        let info = HealthInfo {
            last_slow_op: Some("key".into()),
            last_slow_ms: Some(412),
            last_slow_input_len: Some(37),
            ..HealthInfo::default()
        };
        let text = serde_json::to_string(&info).unwrap();
        assert!(text.contains(r#""last_slow_op":"key""#), "{text}");
        assert!(text.contains(r#""last_slow_ms":412"#), "{text}");
        assert!(text.contains(r#""last_slow_input_len":37"#), "{text}");
        let parsed: HealthInfo = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, info);

        let map = info.as_info();
        assert_eq!(map.get("last_slow_op").map(String::as_str), Some("key"));
        assert_eq!(map.get("last_slow_ms").map(String::as_str), Some("412"));
        assert_eq!(
            map.get("last_slow_input_len").map(String::as_str),
            Some("37")
        );

        // 沒有慢請求時三欄都不出現，舊外殼看到的形狀不變。
        let empty = HealthInfo::default();
        let text = serde_json::to_string(&empty).unwrap();
        assert!(!text.contains("last_slow"), "{text}");
        let map = empty.as_info();
        assert!(!map.contains_key("last_slow_op"));
        assert!(!map.contains_key("last_slow_ms"));
        assert!(!map.contains_key("last_slow_input_len"));
    }

    #[test]
    fn health_response_round_trips_with_concrete_wire_shape() {
        let info = HealthInfo {
            draining: true,
            connections: 2,
            sessions: 3,
            output_simplified: true,
            ..HealthInfo::default()
        };
        let response = Response::Health { info: info.clone() };
        let text = serde_json::to_string(&response).unwrap();
        assert_eq!(
            text,
            r#"{"op":"health","info":{"draining":true,"connections":2,"sessions":3,"output_simplified":true}}"#
        );
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), response);

        let minimal: Response = serde_json::from_str(r#"{"op":"health"}"#).unwrap();
        assert_eq!(
            minimal,
            Response::Health {
                info: HealthInfo::default()
            }
        );
    }

    #[test]
    fn ready_carries_the_engine_session_id() {
        let ready = Response::Ready {
            protocol: PROTOCOL_VERSION,
            engine: "ht-engine 0.1.0".into(),
            session: 7,
            bindings: BTreeMap::new(),
        };
        let text = serde_json::to_string(&ready).unwrap();
        assert_eq!(
            text,
            r#"{"op":"ready","protocol":8,"engine":"ht-engine 0.1.0","session":7}"#
        );
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), ready);
    }

    #[test]
    fn ready_defaults_to_session_one_for_old_engine_shape() {
        let old = r#"{"op":"ready","protocol":3,"engine":"ht-engine/0.1.0"}"#;
        assert_eq!(
            serde_json::from_str::<Response>(old).unwrap(),
            Response::Ready {
                protocol: 3,
                engine: "ht-engine/0.1.0".into(),
                session: 1,
                bindings: BTreeMap::new(),
            }
        );
    }

    #[test]
    fn health_accepts_old_shape_and_round_trips_settings_fields() {
        let old: Response =
            serde_json::from_str(r#"{"op":"health","info":{"sessions":1}}"#).unwrap();
        let Response::Health { info } = old else {
            panic!("應是 Health");
        };
        assert!(info.bindings.is_empty());
        assert_eq!(info.settings_revision, 0);
        assert!(info.settings_error.is_none());

        let info = HealthInfo {
            bindings: [
                ("emoji_palette".to_string(), "ctrl+alt+.".to_string()),
                ("symbol_menu".to_string(), "ctrl+alt+,".to_string()),
            ]
            .into_iter()
            .collect(),
            settings_revision: 7,
            settings_error: Some("壞檔".to_string()),
            ..HealthInfo::default()
        };
        let text = serde_json::to_string(&Response::Health { info: info.clone() }).unwrap();
        assert_eq!(
            serde_json::from_str::<Response>(&text).unwrap(),
            Response::Health { info }
        );
    }

    #[test]
    fn acknowledged_and_vocab_responses_round_trip() {
        let ack = Response::Acknowledged { session: 9 };
        let text = serde_json::to_string(&ack).unwrap();
        assert_eq!(text, r#"{"op":"acknowledged","session":9}"#);
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), ack);

        let ack_zero: Response = serde_json::from_str(r#"{"op":"acknowledged"}"#).unwrap();
        assert_eq!(ack_zero, Response::Acknowledged { session: 0 });

        let vocab = Response::Vocab {
            vocab: VocabInfo {
                ok: true,
                changed: true,
                error: None,
                raw: None,
            },
        };
        let text = serde_json::to_string(&vocab).unwrap();
        assert_eq!(text, r#"{"op":"vocab","vocab":{"ok":true,"changed":true}}"#);
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), vocab);
    }

    #[test]
    fn unsupported_is_distinct_from_unknown_op() {
        let unsupported = Response::error(ErrorCode::Unsupported, "ht 尚未支援 vocab");
        let text = serde_json::to_string(&unsupported).unwrap();
        assert_eq!(
            text,
            r#"{"op":"error","code":"unsupported","message":"ht 尚未支援 vocab"}"#
        );
        let unknown = Response::error(ErrorCode::UnknownOp, "未知的操作");
        assert_ne!(unsupported, unknown);
        assert!(text.contains("unsupported"));
    }

    // ---- 版本 6 請求／回應 id（envelope）的線格式測試 ----

    #[test]
    fn request_envelope_carries_id_beside_op() {
        let envelope = RequestEnvelope {
            id: 7,
            admin_token: None,
            request: Request::Key {
                key: Key::char('ㄇ', false),
            },
        };
        let text = serde_json::to_string(&envelope).unwrap();
        assert!(text.starts_with(r#"{"id":7,"op":"key""#), "{text}");
        assert_eq!(
            serde_json::from_str::<RequestEnvelope>(&text).unwrap(),
            envelope
        );
    }

    #[test]
    fn request_envelope_defaults_id_to_zero_and_omits_it() {
        // 舊訊框沒有 id：反序列化補 0，序列化時不寫入，線格式與裸 Request 相同。
        let old: RequestEnvelope = serde_json::from_str(r#"{"op":"snapshot"}"#).unwrap();
        assert_eq!(old.id, 0);
        assert_eq!(old.request, Request::Snapshot);
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"op":"snapshot"}"#);
    }

    #[test]
    fn request_envelope_captures_unknown_op_with_id() {
        // 不認識的 op 連同 id 一起收下，引擎才能回 UnknownOp 並讓外殼對上號。
        let envelope: RequestEnvelope =
            serde_json::from_str(r#"{"id":3,"op":"teleport"}"#).unwrap();
        assert_eq!(envelope.id, 3);
        assert_eq!(envelope.request, Request::Unknown);
    }

    #[test]
    fn request_envelope_carries_admin_token_only_when_present() {
        let token = "ab".repeat(32);
        let envelope = RequestEnvelope {
            id: 0,
            admin_token: Some(token.clone()),
            request: Request::Shutdown,
        };
        let text = serde_json::to_string(&envelope).unwrap();
        assert!(
            text.contains(&format!(r#""admin_token":"{token}""#)),
            "{text}"
        );
        assert_eq!(
            serde_json::from_str::<RequestEnvelope>(&text).unwrap(),
            envelope
        );
        let bare = RequestEnvelope::new(0, Request::Shutdown);
        assert_eq!(
            serde_json::to_string(&bare).unwrap(),
            r#"{"op":"shutdown"}"#
        );
    }

    #[test]
    fn response_envelope_echoes_request_id() {
        let envelope = ResponseEnvelope {
            id: 9,
            response: Response::State {
                committed: String::new(),
                preedit: "ㄇ".into(),
                cursor: 1,
                candidates: vec![],
                details: vec![],
                segments: vec![],
                highlighted: 0,
                cursor_rune: 1,
                suggestion: None,
                label: None,
                navigating: false,
                rows: 0,
                columns: 0,
                handled: Some(true),
                menu: None,
                output_simplified: None,
            },
        };
        let text = serde_json::to_string(&envelope).unwrap();
        assert!(text.starts_with(r#"{"id":9,"op":"state""#), "{text}");
        let parsed: ResponseEnvelope = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, envelope);
        assert_eq!(parsed.id, 9, "id 要原樣回帶");
    }

    #[test]
    fn response_envelope_accepts_old_idless_shape() {
        // 沒有請求背景的協定錯誤（BadFrame 等）與舊訊框沒有 id：補 0。
        let envelope: ResponseEnvelope =
            serde_json::from_str(r#"{"op":"error","code":"bad_frame","message":"x"}"#).unwrap();
        assert_eq!(envelope.id, 0);
        assert!(matches!(envelope.response, Response::Error { .. }));
        assert_eq!(
            serde_json::to_string(&envelope).unwrap(),
            r#"{"op":"error","code":"bad_frame","message":"x"}"#
        );
    }

    #[test]
    fn bare_response_still_parses_envelope_wire() {
        // 引擎送帶 id 的訊框時，只認 Response 的舊呼叫端（ht-transport、smoke）
        // 忽略 id 照常解析；反之裸 Response 的訊框也能解成 envelope。
        let wire = r#"{"id":5,"op":"ready","protocol":6,"engine":"ht-engine","session":1}"#;
        let bare: Response = serde_json::from_str(wire).unwrap();
        assert!(matches!(bare, Response::Ready { protocol: 6, .. }));
        let envelope: ResponseEnvelope = serde_json::from_str(wire).unwrap();
        assert_eq!(envelope.id, 5);
        assert_eq!(envelope.response, bare);
    }

    #[test]
    fn validate_rejects_broken_invariants() {
        let ok: Response = serde_json::from_str(
            r#"{"op":"state","preedit":"我","cursor":1,"candidates":["我"],"highlighted":0,"cursor_rune":1}"#,
        )
        .unwrap();
        assert!(ok.validate().is_ok());
        for raw in [
            // details 與 candidates 不等長
            r#"{"op":"state","preedit":"我","cursor":1,"candidates":["我","窩"],"details":[{"reading":"ㄨㄛˇ","source":"lexicon","cost":0}]}"#,
            // highlighted 越界
            r#"{"op":"state","preedit":"我","cursor":1,"candidates":["我"],"highlighted":5}"#,
            // cursor 超出 preedit
            r#"{"op":"state","preedit":"我","cursor":9,"candidates":[],"cursor_rune":9}"#,
            // segments 重疊
            r#"{"op":"state","preedit":"我們","cursor":2,"candidates":[],"segments":[{"start":0,"end":2,"mode":"zhuyin","script":"han"},{"start":1,"end":2,"mode":"zhuyin","script":"han"}]}"#,
        ] {
            let response: Response = serde_json::from_str(raw).unwrap();
            assert!(response.validate().is_err(), "{raw} 應被拒");
        }
        assert!(Request::Literal {
            text: "x".repeat(MAX_LITERAL_BYTES + 1),
            session: 0,
        }
        .validate()
        .is_err());
    }
}
