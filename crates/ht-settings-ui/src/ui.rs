//! 畫面：分頁、設定項目與資訊列。
//!
//! 用 GPUI Kit 的 `component::setting` 元件組頁面。開關與下拉一改就存檔；文字
//! 欄位（快捷鍵）在 Enter 或失焦時才存檔，避免打到一半的 chord 被驗證擋掉。
//! 快捷鍵另外有「錄製」按鈕，錄製期間由 App 層攔截器吃掉按鍵；切到別的
//! 分頁時會自動取消錄製。成功後走同一條存檔路徑。純顯示的資訊列用
//! `SettingField::render`，不假裝有設定鍵。

use gpui_kit::component::{
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings as SettingsPanel},
    v_flex, ActiveTheme, Disableable, Sizable, StyledExt,
};
use gpui_kit::*;

use ht_settings::ChordError;

use crate::options::{self, Kind, Opt};
use crate::state::SettingsView;

/// 文字設定欄位的輸入狀態；`_subscription` 活著才會收到 InputEvent。
struct TextFieldState {
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// App 層級的錄製攔截器；`Subscription` 活著才會持續收到按鍵。
struct KeyCapture {
    _subscription: Subscription,
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();

        // 錄製欄位只在目前分頁會 render。若上一幀之後就沒再看到它，代表
        // 使用者切走了，直接取消錄製，避免掛著看不到的錄製狀態。
        self.render_seq = self.render_seq.wrapping_add(1);
        if self.recording.is_some() && self.recording_seen_seq.wrapping_add(1) < self.render_seq {
            self.cancel_recording();
        }

        // 攔截器綁在 App 層級，不看目前焦點。這樣錄製中就算滑鼠點了側邊欄，
        // 按鍵仍會先被吃掉，不會漏給其他控制項或應用程式。
        let key_view = this.clone();
        let _capture = _window.use_keyed_state("settings-key-capture", cx, move |_, cx| {
            let subscription = cx.intercept_keystrokes(move |event, _, cx| {
                let Some(key) = key_view.read(cx).recording.clone() else {
                    return;
                };
                let keystroke = &event.keystroke;
                if keystroke.is_modifier_key() {
                    // 只按 Shift／Ctrl 本身還不算組合鍵，繼續等。
                    cx.stop_propagation();
                    return;
                }
                cx.stop_propagation();
                if keystroke.key == "escape" {
                    key_view.update(cx, |view, cx| {
                        view.cancel_recording();
                        cx.notify();
                    });
                    return;
                }
                let candidate = chord_candidate(keystroke);
                key_view.update(cx, |view, cx| {
                    view.record_chord(&key, candidate);
                    cx.notify();
                });
            });
            KeyCapture {
                _subscription: subscription,
            }
        });

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(header(self, cx))
            .child(
                div().flex_1().min_h_0().child(
                    SettingsPanel::new("settings-panel")
                        .page(zh_page(&this, self))
                        .page(ja_page(&this, self))
                        .page(input_page(&this, self))
                        .page(style_page(&this, self))
                        .page(data_page(&this, self)),
                ),
            )
    }
}

/// 把 GPUI 的按鍵事件轉成 chord 候選字串。
///
/// 修飾鍵照 `Chord` 的順序排；平台鍵（cmd／win）與 fn 不在 chord 語法內，
/// 一律當成沒有合法修飾鍵，交給 `Chord::parse` 回 `NoModifier` 的中文訊息。
fn chord_candidate(keystroke: &Keystroke) -> Result<String, ChordError> {
    if keystroke.modifiers.platform || keystroke.modifiers.function {
        return Err(ChordError::NoModifier);
    }
    let mut text = String::new();
    if keystroke.modifiers.control {
        text.push_str("ctrl+");
    }
    if keystroke.modifiers.alt {
        text.push_str("alt+");
    }
    if keystroke.modifiers.shift {
        text.push_str("shift+");
    }
    text.push_str(&keystroke.key);
    Ok(text)
}

fn header(view: &SettingsView, cx: &App) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let mut banner = v_flex().gap_1();
    banner = banner.child(
        Label::new("設定檔儲存後，引擎會在 1 秒內熱重載；快捷鍵表最多 5 秒或下次取得焦點時更新。")
            .id("banner-effect")
            .text_sm()
            .text_color(muted),
    );
    if view.read_only() {
        banner = banner.child(
            Label::new("設定檔來自較新版本，本版只讀不寫。")
                .id("banner-readonly")
                .text_sm()
                .text_color(cx.theme().danger),
        );
    }
    if let Some(error) = &view.load_error {
        banner = banner.child(
            Label::new(format!("設定檔讀取失敗，這次不會寫入：{error}"))
                .id("banner-error")
                .text_sm()
                .text_color(cx.theme().danger),
        );
    }
    for (index, note) in view.notes.iter().enumerate() {
        banner = banner.child(
            Label::new(note.clone())
                .id(("banner-note", index))
                .text_sm()
                .text_color(muted),
        );
    }
    if let Some(message) = view.status.message() {
        let color = if view.status.is_error() {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        banner = banner.child(
            Label::new(message)
                .id("banner-status")
                .text_sm()
                .text_color(color),
        );
    }

    v_flex()
        .gap_2()
        .p_4()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            Label::new("HachiType 設定")
                                .id("title")
                                .text_lg()
                                .font_semibold(),
                        )
                        .child(
                            Label::new(format!("設定檔：{}", view.settings_path.display()))
                                .id("settings-path")
                                .text_sm()
                                .text_color(muted),
                        ),
                )
                .child(
                    v_flex()
                        .items_end()
                        .gap_1()
                        .child(
                            Button::new("restart-engine")
                                .label("重新啟動引擎")
                                .disabled(true),
                        )
                        .child(
                            Label::new("要等安裝器提供服務控制")
                                .id("restart-hint")
                                .text_sm()
                                .text_color(muted),
                        ),
                ),
        )
        .child(banner)
}

fn zh_page(this: &Entity<SettingsView>, view: &SettingsView) -> SettingPage {
    let mut page = SettingPage::new("注音")
        .default_open(true)
        .resettable(true)
        .description("大千注音輸入：學習、注音規則與輸出字形。");
    for group in grouped_items(&options::ZH, this, view) {
        page = page.group(group);
    }
    page
}

fn ja_page(this: &Entity<SettingsView>, view: &SettingsView) -> SettingPage {
    let mut page = SettingPage::new("日文")
        .resettable(true)
        .description("日文かな漢字変換的路徑與候選。");
    for group in grouped_items(&options::JA, this, view) {
        page = page.group(group);
    }
    page
}

fn input_page(this: &Entity<SettingsView>, view: &SettingsView) -> SettingPage {
    let mut page = SettingPage::new("輸入")
        .resettable(true)
        .description("快捷鍵、主要語言與中英切換；第一次開啟即可修改。");
    for group in grouped_items(&options::INPUT, this, view) {
        page = page.group(group);
    }
    page
}

fn style_page(this: &Entity<SettingsView>, view: &SettingsView) -> SettingPage {
    let mut page = SettingPage::new("習慣")
        .resettable(true)
        .description("Shift 組合與標點風格；只影響按鍵路徑，不影響候選排序。");
    for group in grouped_items(&options::STYLE, this, view) {
        page = page.group(group);
    }
    page
}

/// 把相鄰且同群組的設定項目收成一個 `SettingGroup`。
fn grouped_items(
    opts: &'static [Opt],
    this: &Entity<SettingsView>,
    view: &SettingsView,
) -> Vec<SettingGroup> {
    let mut groups: Vec<SettingGroup> = Vec::new();
    let mut current: Option<(&'static str, Vec<SettingItem>)> = None;
    for opt in opts {
        match &mut current {
            Some((title, items)) if *title == opt.group => {
                items.push(option_item(this, view, opt));
            }
            _ => {
                if let Some((title, items)) = current.take() {
                    groups.push(SettingGroup::new().title(title).items(items));
                }
                current = Some((opt.group, vec![option_item(this, view, opt)]));
            }
        }
    }
    if let Some((title, items)) = current {
        groups.push(SettingGroup::new().title(title).items(items));
    }
    groups
}

fn data_page(this: &Entity<SettingsView>, view: &SettingsView) -> SettingPage {
    let data = &view.data;
    let state_label = match data.settings_state {
        ht_settings::FileState::Ok => "可讀取".to_string(),
        ht_settings::FileState::Missing => "第一次開啟時建立；目前尚未建立".to_string(),
        ht_settings::FileState::Corrupt => "無法解析；本程式不會覆寫".to_string(),
        ht_settings::FileState::Unreadable => "讀不到；本程式不會寫入".to_string(),
    };

    SettingPage::new("資料")
        .resettable(false)
        .description("資料根目錄、manifest 版本與模型檔狀態。")
        .group(
            SettingGroup::new()
                .title("位置")
                .item(info_item(
                    "資料根目錄",
                    "引擎的 --data；模型、詞典與設定檔都在這下面。",
                    data.root.display().to_string(),
                    false,
                ))
                .item(info_item(
                    "設定檔",
                    "設定程式讀寫的檔案；與 ht-engine 的 --settings 相同。",
                    format!("{}（{state_label}）", data.settings_path.display()),
                    data.settings_state == ht_settings::FileState::Corrupt
                        || data.settings_state == ht_settings::FileState::Unreadable,
                ))
                .item(rescan_item(this)),
        )
        .group(
            SettingGroup::new()
                .title("Manifest")
                .item(info_item(
                    "模型集合 manifest",
                    "models/manifest.json 的 schema；模型角色由它決定。",
                    data.model_manifest
                        .clone()
                        .unwrap_or_else(|| "找不到 models/manifest.json".to_string()),
                    data.model_manifest.is_none(),
                ))
                .item(info_item(
                    "注音資料包 manifest",
                    "build-zh/manifest.json 的格式與詞條數。",
                    data.zh_manifest
                        .clone()
                        .unwrap_or_else(|| "找不到 build-zh/manifest.json".to_string()),
                    data.zh_manifest.is_none(),
                )),
        )
        .group(SettingGroup::new().title("模型").item(model_item(
            "Jinen tokenizer",
            "Jinen 的 tokenizer；可從 HT_JINEN_TOKENIZER 或資料 manifest 覆寫。",
            &data.jinen_tokenizer,
            "需下載",
        )))
}

fn option_item(this: &Entity<SettingsView>, view: &SettingsView, opt: &Opt) -> SettingItem {
    let disabled = !view.editable();
    let default = view.defaults.value(opt.key).unwrap_or_default();

    match &opt.kind {
        Kind::Switch => {
            let read_view = this.clone();
            let write_view = this.clone();
            let key = opt.key;
            SettingItem::new(
                opt.title,
                SettingField::switch(
                    move |cx| read_view.read(cx).value(key) == "on",
                    move |on, cx| {
                        write_view.update(cx, |view, cx| {
                            view.apply_bool(key, on);
                            cx.notify();
                        });
                    },
                )
                .default_value(default == "on"),
            )
            .description(options::description(opt, &view.defaults))
            .disabled(disabled)
        }
        Kind::Choice(choices) => {
            let read_view = this.clone();
            let write_view = this.clone();
            let key = opt.key;
            let choices: Vec<(SharedString, SharedString)> = choices
                .iter()
                .map(|choice| (choice.value.into(), choice.label.into()))
                .collect();
            SettingItem::new(
                opt.title,
                SettingField::dropdown(
                    choices,
                    move |cx| SharedString::from(read_view.read(cx).value(key)),
                    move |value: SharedString, cx| {
                        write_view.update(cx, |view, cx| {
                            view.apply(key, &value);
                            cx.notify();
                        });
                    },
                )
                .default_value(SharedString::from(default)),
            )
            .description(options::description(opt, &view.defaults))
            .disabled(disabled)
        }
        Kind::Text => keybind_item(this, view, opt, disabled),
    }
}

/// 快捷鍵欄位：輸入框、重設按鈕、chord 語法說明與欄位錯誤都在同一區塊。
fn keybind_item(
    this: &Entity<SettingsView>,
    view: &SettingsView,
    opt: &Opt,
    disabled: bool,
) -> SettingItem {
    let read_view = this.clone();
    let write_view = this.clone();
    let reset_view = this.clone();
    let this = this.clone();
    let key = opt.key;
    let title = opt.title;
    let help = options::chord_help(opt, &view.defaults);

    // 快捷鍵要整段打完才能驗證，所以不像開關／下拉那樣每個 Change 都存檔；
    // 只有在 Enter 或失焦時才交給 Settings::set，錯誤會留在欄位下方與狀態列。
    SettingItem::render(move |options, window, cx| {
        let value = SharedString::from(read_view.read(cx).value(key));
        let error = read_view.read(cx).field_error(key).map(ToOwned::to_owned);
        let recording = read_view.read(cx).is_recording(key);
        if recording {
            read_view.update(cx, |view, _| view.mark_recording_rendered(key));
        }
        let muted = cx.theme().muted_foreground;
        let state = window.use_keyed_state(
            SharedString::from(format!(
                "text-state-{}-{}-{}",
                options.page_ix(),
                options.group_ix(),
                options.item_ix()
            )),
            cx,
            {
                let write_view = write_view.clone();
                let value = value.clone();
                move |window, cx| {
                    let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                    let _subscription = cx.subscribe(&input, {
                        move |_, input, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                                let value = input.read(cx).value();
                                write_view.update(cx, |view, cx| {
                                    view.apply(key, &value);
                                    cx.notify();
                                });
                            }
                        }
                    });
                    TextFieldState {
                        input,
                        _subscription,
                    }
                }
            },
        );

        // 外部改動（或存檔失敗後離開欄位）時把顯示值拉回設定值；
        // 正在輸入時不要覆蓋使用者打到一半的內容。
        state.update(cx, |state, cx| {
            let editing = state.input.read(cx).focus_handle(cx).is_focused(window);
            if !editing && state.input.read(cx).value() != value {
                state.input.update(cx, |input, cx| {
                    input.set_value(value.clone(), window, cx);
                });
            }
        });

        // 錄製時把焦點放在「取消錄製」按鈕上；按鍵由 App 層攔截器吃掉。
        let record_focus = window
            .use_keyed_state(
                SharedString::from(format!("record-focus-{key}")),
                cx,
                |_, cx| cx.focus_handle(),
            )
            .read(cx)
            .clone();

        let reset_view = reset_view.clone();
        let state = state.read(cx);
        let field: AnyElement = if recording {
            div()
                .id(SharedString::from(format!("keybind-recording-group-{key}")))
                .aria_label(format!("{title}：請按下要使用的組合鍵…"))
                .child(
                    Label::new("請按下要使用的組合鍵…")
                        .id(SharedString::from(format!("keybind-recording-{key}")))
                        .text_sm(),
                )
                .into_any_element()
        } else {
            Input::new(&state.input)
                .id(SharedString::from(format!("keybind-input-{key}")))
                .aria_label(title)
                .disabled(options.is_disabled())
                .with_size(options.size())
                .w_full()
                .into_any_element()
        };
        let record_view = this.clone();
        let click_focus = record_focus.clone();
        let record = Button::new(SharedString::from(format!("record-keybind-{key}")))
            .label(if recording { "取消錄製" } else { "錄製" })
            .accessibility_label(if recording {
                format!("取消錄製{title}")
            } else {
                format!("錄製{title}")
            })
            .small()
            .disabled(options.is_disabled())
            .track_focus(&record_focus)
            .on_click(move |_, window, cx| {
                window.focus(&click_focus, cx);
                record_view.update(cx, |view, cx| {
                    if view.is_recording(key) {
                        view.cancel_recording();
                    } else {
                        view.begin_recording(key);
                    }
                    cx.notify();
                });
            })
            .into_any_element();
        let reset = Button::new(SharedString::from(format!("reset-keybind-{key}")))
            .label("重設為預設")
            .small()
            .disabled(options.is_disabled())
            .on_click(move |_, _, cx| {
                reset_view.update(cx, |view, cx| {
                    view.reset_to_default(key);
                    cx.notify();
                });
            })
            .into_any_element();

        let mut item = v_flex()
            .w_full()
            .gap_2()
            .child(Label::new(title).text_sm())
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(field))
                    .child(record)
                    .child(reset),
            )
            .child(
                Label::new(help.format.clone())
                    .id(SharedString::from(format!("keybind-help-format-{key}")))
                    .text_sm()
                    .text_color(muted),
            )
            .child(
                Label::new(help.modifiers)
                    .id(SharedString::from(format!("keybind-help-modifiers-{key}")))
                    .text_sm()
                    .text_color(muted),
            )
            .child(
                Label::new(help.keys)
                    .id(SharedString::from(format!("keybind-help-keys-{key}")))
                    .text_sm()
                    .text_color(muted),
            );
        if let Some(error) = error {
            item = item.child(
                Label::new(error)
                    .id(SharedString::from(format!("keybind-error-{key}")))
                    .text_sm()
                    .text_color(cx.theme().danger),
            );
        }
        item.into_any_element()
    })
    .keywords([opt.title, "快捷鍵", "chord"])
    .disabled(disabled)
}

fn info_item(
    title: &'static str,
    description: impl Into<SharedString>,
    value: String,
    bad: bool,
) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |_, _, cx| {
            Label::new(value.clone())
                .id(title)
                .text_sm()
                .text_color(if bad {
                    cx.theme().danger
                } else {
                    cx.theme().foreground
                })
        }),
    )
    .description(description.into())
}

/// 顯示模型檔狀態：有檔案就寫「已安裝」，缺檔才用警告色顯示 `missing`。
///
/// 這裡只列仍在使用或隨 MSI 散布的角色；已移除的角色不在模型清單，
/// 不會被誤報成「缺少」。
fn model_item(
    title: &'static str,
    description: &'static str,
    path: &Option<std::path::PathBuf>,
    missing: &'static str,
) -> SettingItem {
    match path {
        Some(_) => info_item(title, description, "已安裝".to_string(), false),
        None => info_item(title, description, missing.to_string(), true),
    }
}

fn rescan_item(this: &Entity<SettingsView>) -> SettingItem {
    let view = this.clone();
    SettingItem::render(move |_, _, _cx| {
        Button::new("rescan-data")
            .label("重新檢查")
            .on_click({
                let view = view.clone();
                move |_, _, cx| {
                    view.update(cx, |view, cx| {
                        view.rescan();
                        cx.notify();
                    });
                }
            })
            .into_any_element()
    })
    .keywords(["資料", "模型", "manifest"])
    .description("重新讀取資料根目錄與模型檔。")
}
