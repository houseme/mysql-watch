#!/usr/bin/env bash
# Run from an Apple Silicon build host with the locked registry cache.
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTUP_TOOLCHAIN=stable
[[ $(uname -sm) = "Darwin arm64" ]]
version=$(awk -F'"' '/^version =/{print $2;exit}' Cargo.toml)
mkdir -p target dist
stage=$(mktemp -d "$PWD/target/release-stage.XXXXXX")
out="$PWD/dist/$version"
mkdir -p "$out"
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src"
cargo build --release --locked --offline --no-default-features >target/native10.log 2>&1
cargo portable build --target x86_64-pc-windows-gnu --release --locked --no-default-features --offline --audit >target/win10.log 2>&1
cargo portable build --target x86_64-unknown-linux-musl --release --locked --no-default-features --offline --audit >target/linux10.log 2>&1
for os in macos-arm64 windows-x64 linux-x64; do
  name=mysql-watch-$version-$os
  root="$stage/$name"
  mkdir -p "$root"/{deploy,config,examples,licenses,validation/"$version"}
  case "$os" in
    macos-arm64) triple=aarch64-apple-darwin; bin=target/release/mysql-watch
      cp deploy/*.plist "$root/deploy/com.example.mysql-watch.plist";;
    windows-x64) triple=x86_64-pc-windows-gnu; bin=target/$triple/release/mysql-watch.exe
      cp deploy/*.ps1 "$root/deploy/";;
    linux-x64) triple=x86_64-unknown-linux-musl; bin=target/$triple/release/mysql-watch
      cp deploy/*.service "$root/deploy/";;
  esac
  cp config/*.example.toml "$root/config/"
  cp examples/{slow.log,second.log,storm.json,performance.json} business/demo.html "$root/examples/"
  cp README.md ROADMAP.md Cargo.toml Cargo.lock "$root/"
  cp -R docs "$root/"
  cp -R validation/"$version"/. "$root/validation/$version/"
  find "$root" -type f ! -name 'Cargo.*' -exec sed -i '' -e 's/longyou/example/g;s/cwt25_game/shop/g;s/user_activity_info/orders/g;s/sp_activity_add_byid/sp_order_update/g;s/sp_activity_info/sp_order_info/g' {} +
  cp "$bin" "$root/"
  if LC_ALL=C grep -aErql 'longyou|cwt25_game|user_activity_info|sp_activity_|/Users/' "$root"; then
    echo "Review identifiers in $root" >&2; exit 1
  fi
  cargo metadata --no-default-features --offline --locked --format-version 1 --filter-platform "$triple" > "$stage/meta.json"
  jq -r '.packages[]|select(.source != null)|[.name,.version,(.license // "REVIEW"),(.repository // "-")]|@tsv' "$stage/meta.json" | LC_ALL=C sort > "$root/THIRD-PARTY.tsv"
  jq -r '.packages[]|select(.source != null)|[.name+"-"+.version,.manifest_path]|@tsv' "$stage/meta.json" |
  while IFS=$'\t' read -r crate manifest; do
    path=$(dirname "$manifest")
    for file in "$path"/{LICENSE*,COPYING*,NOTICE*,LICENCE*}; do
      if [[ -f $file ]]; then
        mkdir -p "$root/licenses/$crate"
        cp "$file" "$root/licenses/$crate/"
      fi
    done
    if [[ ! -d $root/licenses/$crate ]]; then echo "$crate" >> "$root/REVIEW.txt"; fi
  done
  (cd "$stage"; zip -q -r "$name.zip" "$name"; unzip -tq "$name.zip")
  mv "$stage/$name.zip" "$out/"
done
cd "$out"
shasum -a 256 mysql-watch-"$version"-*.zip > SHA256SUMS
shasum -a 256 -c SHA256SUMS
if [[ -n ${SIGNING_KEY:-} ]]; then
  openssl dgst -sha256 -sign "$SIGNING_KEY" -out SHA256SUMS.sig SHA256SUMS
else
  if [[ -e SHA256SUMS.sig ]]; then mv SHA256SUMS.sig "$stage/previous.sig"; fi
  echo "Unsigned internal builds only"
fi
