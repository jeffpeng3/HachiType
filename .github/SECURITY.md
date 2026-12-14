# Security Policy

## 回報漏洞

請不要用公開 issue 回報安全漏洞。請透過 GitHub 的 private
vulnerability reporting 回報：到 repo 的 **Security** 分頁 →
**Report a vulnerability**（GitHub Security Advisories）。

> 維護者注意：此管道需要在 GitHub repo 設定中開啟 private
> vulnerability reporting 才會出現；若尚未開啟，請先開啟再對外
> 公布本文件。本文件不列私人信箱，避免信箱失效時回報石沉大海。

回報時請附：

- 受影響的版本（`ht-cli --version` 或安裝包檔名）與 Windows 版本。
- 重現步驟與最小範例；若涉及輸入內容，請用假資料，不要附個人
  輸入紀錄、個人詞庫（`personal.json`）或設定檔原文。
- 你判斷的影響範圍（例如本機提權、資料外洩、引擎崩潰）。

## 支援版本

只支援最新 release。舊版的安全問題請升級到最新版驗證是否已修復。

## 範圍

- 在範圍內：`ht-engine`、`ht-tsf` DLL、設定程式、安裝器、
  資料包完整性（manifest／SHA-256 驗證繞過）與更新路徑。
- 不在範圍內：第三方模型與詞典內容本身的問題（請回報上游，
  出處見 [`legal/THIRD-PARTY-NOTICES.md`](../legal/THIRD-PARTY-NOTICES.md)）；
  需要實體存取或已登入使用者帳號才能觸發、且不跨越信任邊界的問題。

## 處理方式

維護者確認後會在 Security Advisory 內回覆、修復並協調揭露時間；
修復進 release 後才公開細節。請在修復釋出前不要公開漏洞內容。
