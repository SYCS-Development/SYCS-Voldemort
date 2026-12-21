#!/usr/bin/env bash
# 本番（overlays/prod-tunnel-cluster）を 1 枚の YAML に展開する。Portainer の GitOps が読むためのもの
# （Portainer の Kubernetes の Git デプロイは kustomize を読めない。docs/K8S.ja.md の 10.）。CI（.github/workflows/k8s.yml の
# render）から呼ぶ。手元では回さない。
#
#   tools/k8s/render-prod.sh <イメージの名札> <書き出す先> [<いまの展開>]
#
# - 自分たちの 7 つのイメージ（ghcr.io/sycs-development/sycs-voldemort-*）の名札を <イメージの名札>（sha-<コミット> か main）に
#   置き換える。postgres・valkey・cloudflared は overlay のまま
# - 置き換えたイメージが GHCR にあるか確かめる（無い参照を Portainer に apply させない）
# - <いまの展開> があれば、中身（層と設定。ラベルと作った時刻は見ない）が同じイメージは、いまの参照のままにする。
#   コードを触らない commit（文書だけなど）で Pod を入れ替えないため
# - 展開した結果が、イメージの参照のほかは overlay をそのまま展開したものと同じことを確かめる（StatefulSet の
#   volumeClaimTemplates のように、作ったあとに変えられないものが違うと、Portainer の apply が落ちる）
# - Secret と、運用する人が作る ConfigMap の sycs-site が入っていないことを確かめる
#
# 書き出す先には、1 行目に「# source: <この commit>」を付ける（どの commit の展開かを、次の回が読む）。
set -euo pipefail

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
  echo "usage: $0 <image tag> <output> [<current rendered yaml>]" >&2
  exit 2
fi
tag=$1
out=$2
current=${3:-}

root=$(git rev-parse --show-toplevel)
source_sha=$(git -C "$root" rev-parse HEAD)
overlay=deploy/k8s/overlays/prod-tunnel-cluster
registry=ghcr.io/sycs-development
names="sycs-voldemort-bot-rs sycs-voldemort-admin-rs sycs-voldemort-web-rs sycs-voldemort-cdn-rs sycs-voldemort-nginx sycs-voldemort-postgres-backup sycs-voldemort-statuspage-report"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# 中身の印。層（rootfs）と動かし方（config）だけを見る。ラベル（org.opencontainers.image.revision は commit ごとに
# 変わる）・作った時刻・履歴は外す。読めなければ空を返す。
fingerprint() {
  docker buildx imagetools inspect "$1" --format '{{json .Image}}' 2>/dev/null \
    | jq -S -c 'del(.created, .history, .config.Labels)' 2>/dev/null || true
}

# 1. overlay をそのまま展開したもの（比べる元）。
kustomize build "$root/$overlay" > "$work/plain.yaml"

# 2. 写しの上で、イメージの参照を置き換える（リポジトリの kustomization は触らない。main のまま）。
cp -R "$root/deploy" "$work/deploy"
echo "| image | reference |" >> "$work/summary.md"
echo "| --- | --- |" >> "$work/summary.md"
for name in $names; do
  wanted="$registry/$name:$tag"
  new_print=$(fingerprint "$wanted")
  if [ -z "$new_print" ]; then
    echo "::error::$wanted is not in GHCR (or cannot be read). Not rendering a reference that does not exist."
    exit 1
  fi
  ref=$wanted
  note="new"
  if [ -n "$current" ] && [ -f "$current" ]; then
    old=$(grep -o -E "image: $registry/$name[:@][^[:space:]\"]+" "$current" | head -n 1 | sed 's/^image: //' || true)
    if [ -n "$old" ] && [ "$old" != "$wanted" ]; then
      if [ "$(fingerprint "$old")" = "$new_print" ]; then
        ref=$old
        note="unchanged (kept)"
      fi
    elif [ "$old" = "$wanted" ]; then
      note="same reference"
    fi
  fi
  (cd "$work/$overlay" && kustomize edit set image "$registry/$name=$ref")
  echo "| \`$name\` | \`$ref\` ($note) |" >> "$work/summary.md"
done
kustomize build "$work/$overlay" > "$work/rendered.yaml"

# 3. イメージの参照のほかは、overlay の展開と同じであること。
strip_ours() {
  sed -E "s#(image: $registry/sycs-voldemort-[a-z-]+)[:@].*#\1#" "$1"
}
if ! diff -u <(strip_ours "$work/plain.yaml") <(strip_ours "$work/rendered.yaml"); then
  echo "::error::The rendered YAML differs from the overlay in more than the image references."
  exit 1
fi
# 自分たちのイメージは 7 つとも置き換わり、:main が残っていないこと。
for name in $names; do
  if ! grep -q -E "image: $registry/$name[:@]" "$work/rendered.yaml"; then
    echo "::error::$name is missing from the rendered YAML."
    exit 1
  fi
done
if [ "$tag" != main ] && grep -q -E "image: $registry/[a-z-]+:main$" "$work/rendered.yaml"; then
  echo "::error::A :main reference is left in the rendered YAML."
  exit 1
fi

# 4. 秘密と、運用する人が作る ConfigMap は入れない（Portainer が apply すると、手で作ったものを上書きするか消す）。
secrets=$(yq ea '[select(.kind == "Secret")] | length' "$work/rendered.yaml")
site=$(yq ea '[select(.kind == "ConfigMap" and .metadata.name == "sycs-site")] | length' "$work/rendered.yaml")
if [ "$secrets" != 0 ] || [ "$site" != 0 ]; then
  echo "::error::The rendered YAML has a Secret ($secrets) or the ConfigMap sycs-site ($site)."
  exit 1
fi

# 5. StatefulSet の volumeClaimTemplates に名札 app.kubernetes.io/part-of が付いていること。作ったあとに変えられず、
#    付くかどうかが kustomize の版で違った（本番は k3s の kubectl〔中の kustomize 5.8.1〕で、付いた形で作られている。
#    5.8.3 は付けないので、base/postgres.yaml に書いた）。無いと Portainer の apply が「immutable」で落ちる。
#    本番は 2026-12-21 から StatefulSet を持たない（Postgres は CloudNativePG。overlays/prod で外す）ので、0 個でもよい。
missing=$(yq ea '[select(.kind == "StatefulSet") | .spec.volumeClaimTemplates[]
  | select(.metadata.labels["app.kubernetes.io/part-of"] != "sycs-voldemort")] | length' "$work/rendered.yaml")
templates=$(yq ea '[select(.kind == "StatefulSet") | .spec.volumeClaimTemplates[]] | length' "$work/rendered.yaml")
if [ "$missing" != 0 ]; then
  echo "::error::$missing of $templates volumeClaimTemplates lack app.kubernetes.io/part-of=sycs-voldemort (immutable; production has it)."
  exit 1
fi

{
  echo "# source: $source_sha"
  echo "# 自動で作ったもの（.github/workflows/k8s.yml の render）。手で直さない。元は $overlay（main の $source_sha）。"
  echo "# Secret（sycs-postgres・sycs-app・sycs-cloudflared）と ConfigMap の sycs-site は入っていない（手で作る。docs/K8S.ja.md の 3.）。"
  cat "$work/rendered.yaml"
} > "$out"

grep -c '^kind: ' "$out" || true
cat "$work/summary.md"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### Rendered $overlay (images: $tag)"
    cat "$work/summary.md"
  } >> "$GITHUB_STEP_SUMMARY"
fi
