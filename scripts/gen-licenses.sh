#!/usr/bin/env bash
# Collects third-party licenses into THIRD_PARTY_LICENSES/:
#   rust.html  every crate in the Cargo workspace (cargo-about)
#   slint.LICENSE.md  the license Slint is used under (royalty-free 2.0)
#   node.json  every production npm dependency of Pi's coding agent
#   pi.LICENSE Pi's own license
# The release scripts (build-desktop-*.sh) run this. The Pi files are only
# written when scripts/build-makelar.sh has fetched Pi and run `npm ci`.
# Needs: cargo install cargo-about --features cli; node.
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=THIRD_PARTY_LICENSES
mkdir -p "$OUT"

command -v cargo-about >/dev/null || { echo "missing cargo-about: cargo install cargo-about --features cli" >&2; exit 1; }
cargo about generate about.hbs -o "$OUT/rust.html"
# Slint's i-slint-* crates ship no license file, so cargo-about leaves them
# out: copy the license we use Slint under from the slint crate itself.
slint_dir=$(cargo metadata --format-version 1 --locked \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{
      const p=JSON.parse(s).packages.find(p=>p.name==="slint");
      process.stdout.write(p?require("path").dirname(p.manifest_path):"")})')
[ -n "$slint_dir" ] || { echo "slint not found in cargo metadata" >&2; exit 1; }
cp "$slint_dir/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md" "$OUT/slint.LICENSE.md"
echo "Wrote $OUT/{rust.html,slint.LICENSE.md}"

[ -d .cache/pi/node_modules ] || { echo "Skipped Pi's licenses: run scripts/build-makelar.sh first"; exit 0; }
# license-checker misses hoisted workspace deps; npm query sees them.
(cd .cache/pi && npm query '#@earendil-works/pi-coding-agent .prod') \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{
      const rows=JSON.parse(s).map(p=>({name:p.name,version:p.version,license:p.license||"UNKNOWN",path:p.path}));
      process.stdout.write(JSON.stringify(rows,null,2)+"\n")})' > "$OUT/node.json"
cp .cache/pi/LICENSE "$OUT/pi.LICENSE"
echo "Wrote $OUT/{node.json,pi.LICENSE}"
