#!/usr/bin/env bash
# CI-1 簽章政策：決定這次發版能不能繼續 publish。
#
# 用法：
#   scripts/signing-policy.sh <requested:true|false> <signed:true|false>
#
# 參數：
#   requested  build-windows 有沒有拿到 SIGNING_PFX_BASE64 secret。
#   signed     build-windows 是否完成簽章並通過 signtool verify。
#
# 規則：
#   requested=false                    → 允許（exit 0）；Release 說明由
#                                        scripts/release-notes.sh 明寫「未簽章」。
#   requested=true  且 signed=true     → 允許（exit 0）。
#   requested=true  且 signed!=true    → 失敗（exit 1）：有 secret 卻沒簽成，
#                                        不能把「以為簽了」的檔案發出去。
#
# 其他組合或非 true/false 值一律視為設定錯誤（exit 2）。
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "用法：scripts/signing-policy.sh <requested:true|false> <signed:true|false>" >&2
    exit 2
fi

requested=$1
signed=$2

case ${requested} in
    true | false) ;;
    *)
        echo "::error::signing-policy：requested 必須是 true 或 false，得到 ${requested}" >&2
        exit 2
        ;;
esac
case ${signed} in
    true | false) ;;
    *)
        echo "::error::signing-policy：signed 必須是 true 或 false，得到 ${signed}" >&2
        exit 2
        ;;
esac

if [[ ${requested} == false ]]; then
    echo '簽章政策：沒有簽章 secret，允許發未簽章版；Release 說明會標「未簽章」。'
    exit 0
fi

if [[ ${signed} == true ]]; then
    echo '簽章政策：已簽章並通過 signtool verify，允許發版。'
    exit 0
fi

echo '::error::SIGNING_PFX_BASE64 已設定，但簽章或 signtool verify 失敗；拒絕 publish。' >&2
exit 1
