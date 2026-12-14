#!/usr/bin/env python3
"""從 Cargo.lock 產生 SPDX 2.3 JSON SBOM（不連網、不捏造授權）。

用法：scripts/gen-sbom.py [Cargo.lock] [輸出檔]
授權欄位一律 NOASSERTION：Cargo.lock 不含授權，實際授權見
legal/RUST-THIRD-PARTY-NOTICES.md；SBOM 只列套件名／版本／來源/checksum。
"""
import json
import sys
import tomllib
from pathlib import Path

lock_path = Path(sys.argv[1] if len(sys.argv) > 1 else "Cargo.lock")
out_path = Path(sys.argv[2] if len(sys.argv) > 2 else "sbom.spdx.json")
lock = tomllib.loads(lock_path.read_text(encoding="utf-8"))
packages = []
for i, pkg in enumerate(lock.get("package", [])):
    entry = {
        "name": pkg["name"],
        "SPDXID": f"SPDXRef-Package-{i}-{pkg['name']}",
        "versionInfo": pkg["version"],
        "downloadLocation": pkg.get("source", "NOASSERTION"),
        "filesAnalyzed": False,
        "licenseConcluded": "NOASSERTION",
        "licenseDeclared": "NOASSERTION",
        "copyrightText": "NOASSERTION",
    }
    if pkg.get("checksum"):
        entry["checksums"] = [
            {"algorithm": "SHA256", "checksumValue": pkg["checksum"]}
        ]
    packages.append(entry)
doc = {
    "spdxVersion": "SPDX-2.3",
    "dataLicense": "CC0-1.0",
    "SPDXID": "SPDXRef-DOCUMENT",
    "name": "hachitype-sbom",
    "documentNamespace": "https://github.com/jeffpeng3/hachitype/sbom",
    "creationInfo": {"created": "1970-01-01T00:00:00Z", "creators": ["Tool: gen-sbom.py"]},
    "packages": packages,
    "hasExtractedLicensingInfos": [],
}
out_path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
print(f"SBOM：{out_path}（{len(packages)} 個套件）")
