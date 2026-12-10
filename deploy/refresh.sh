#!/usr/bin/env bash
#
# Regenerate the site and, if it changed, bake it into a new nginx image and
# swap the running container for it.
#
# Safe to run unattended. If the generator fails, or the new image fails its
# smoke test, the container that is already serving is left untouched.
#
# Usage:  deploy/refresh.sh [--rebuild-generator] [-- <extra generator args>]
#   e.g.  deploy/refresh.sh -- --force
#
# Exit status: 0 deployed or nothing to do; 2 deployed, but at least one
# source is serving older data (see /status.json); 1 nothing was deployed.
#
# Settings, all optional environment variables:
#   ENGINE       container engine: docker (default) or podman
#   STATE_DIR    generator state, kept between runs (default <repo>/var)
#   LISTEN       address the site is published on (default 127.0.0.1:8080)
#   SITE_TITLE   title shown on the page
#   KEEP_IMAGES  how many past site images to keep for rollback (default 10)

set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENGINE="${ENGINE:-docker}"
STATE_DIR="${STATE_DIR:-$REPO/var}"
OUT_DIR="$REPO/out" # inside the repo so the site image build can copy from it
GEN_IMAGE="${GEN_IMAGE:-phillydata-gen}"
SITE_IMAGE="${SITE_IMAGE:-phillydata-site}"
CONTAINER="${CONTAINER:-phillydata-site}"
LISTEN="${LISTEN:-127.0.0.1:8080}"
KEEP_IMAGES="${KEEP_IMAGES:-10}"

rebuild_generator=0
gen_args=()
while (($#)); do
    case "$1" in
        --rebuild-generator) rebuild_generator=1 ;;
        --) shift; gen_args=("$@"); break ;;
        *) echo "unknown argument: $1" >&2; exit 1 ;;
    esac
    shift
done
if [[ -n "${SITE_TITLE:-}" ]]; then
    gen_args+=(--site-title "$SITE_TITLE")
fi

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*"; }

# --- 1. The generator image, built once and again only when asked ---------

if ((rebuild_generator)) || ! "$ENGINE" image inspect "$GEN_IMAGE:latest" >/dev/null 2>&1; then
    log "building the generator image"
    "$ENGINE" build -t "$GEN_IMAGE:latest" -f "$REPO/Containerfile.gen" "$REPO"
fi

# --- 2. Generate ----------------------------------------------------------

mkdir -p "$STATE_DIR" "$OUT_DIR"

# The generator runs as the calling user so the files it writes are ours.
user_flags=(--user "$(id -u):$(id -g)")
build_flags=()
if [[ "$ENGINE" == podman ]]; then
    user_flags=(--userns=keep-id)
    build_flags=(--format docker) # the OCI format drops HEALTHCHECK
fi
# On SELinux hosts a bind mount must be relabelled for the container.
label=""
if command -v getenforce >/dev/null 2>&1 && [[ "$(getenforce)" == Enforcing ]]; then
    label=":Z"
fi

set +e
"$ENGINE" run --rm "${user_flags[@]}" \
    -v "$STATE_DIR:/state$label" -v "$OUT_DIR:/out$label" \
    "$GEN_IMAGE:latest" run --data-dir /state --out /out/public "${gen_args[@]}"
gen_status=$?
set -e

final_status=0
case "$gen_status" in
    0) ;;
    2) log "generator finished, but at least one source is delayed"; final_status=2 ;;
    *) log "generator failed (exit $gen_status); leaving the running site alone"; exit 1 ;;
esac

content_hash="$(cat "$OUT_DIR/public.content-hash")"

# --- 3. Nothing changed? Then there is nothing to deploy -------------------

running_hash="$("$ENGINE" inspect --format '{{ index .Config.Labels "phillydata.content-hash" }}' "$CONTAINER" 2>/dev/null || true)"
running="$("$ENGINE" inspect --format '{{ .State.Running }}' "$CONTAINER" 2>/dev/null || true)"
if [[ "$running" == true && "$running_hash" == "$content_hash" ]]; then
    log "site unchanged (${content_hash:0:12}); nothing to deploy"
    exit "$final_status"
fi

# --- 4. Bake the output into a new site image ------------------------------

stamp="$(date -u +%Y%m%d-%H%M%S)"
log "building $SITE_IMAGE:$stamp"
"$ENGINE" build "${build_flags[@]}" \
    --label "phillydata.content-hash=$content_hash" \
    -t "$SITE_IMAGE:$stamp" -f "$REPO/Containerfile" "$REPO"

# --- 5. Smoke test it before it replaces anything --------------------------

smoke="$CONTAINER-smoke-$$"
cleanup() { "$ENGINE" rm -f "$smoke" >/dev/null 2>&1 || true; }
trap cleanup EXIT

reject() {
    log "smoke test failed: $1; leaving the running site alone"
    "$ENGINE" rm -f "$smoke" >/dev/null 2>&1 || true
    "$ENGINE" rmi "$SITE_IMAGE:$stamp" >/dev/null 2>&1 || true
    exit 1
}

"$ENGINE" run -d --name "$smoke" "$SITE_IMAGE:$stamp" >/dev/null
page=""
for _ in $(seq 1 30); do
    if page="$("$ENGINE" exec "$smoke" wget -q -O - http://127.0.0.1/ 2>/dev/null)" && [[ -n "$page" ]]; then
        break
    fi
    page=""
    sleep 0.5
done
[[ -n "$page" ]] || reject "the page did not load"
# The credit to the site this one is modelled on must never go missing.
grep -q 'href="https://www.briem.com/econdata.html"' <<<"$page" || reject "the credit to the reference site is missing"
status="$("$ENGINE" exec "$smoke" wget -q -O - http://127.0.0.1/status.json 2>/dev/null || true)"
grep -q '"sources"' <<<"$status" || reject "status.json did not load"
cleanup

# --- 6. Swap the running container -----------------------------------------

previous_image="$("$ENGINE" inspect --format '{{ .Image }}' "$CONTAINER" 2>/dev/null || true)"
"$ENGINE" rm -f "$CONTAINER" >/dev/null 2>&1 || true
if ! "$ENGINE" run -d --name "$CONTAINER" --restart unless-stopped -p "$LISTEN:80" "$SITE_IMAGE:$stamp" >/dev/null; then
    log "the new container did not start"
    "$ENGINE" rm -f "$CONTAINER" >/dev/null 2>&1 || true
    if [[ -n "$previous_image" ]]; then
        log "restarting the previous image"
        "$ENGINE" run -d --name "$CONTAINER" --restart unless-stopped -p "$LISTEN:80" "$previous_image" >/dev/null || true
    fi
    exit 1
fi
"$ENGINE" tag "$SITE_IMAGE:$stamp" "$SITE_IMAGE:latest"
log "now serving $SITE_IMAGE:$stamp on $LISTEN"

# --- 7. Keep the newest few images for rollback ----------------------------

"$ENGINE" image ls --format '{{.Tag}}' "$SITE_IMAGE" \
    | grep -E '^[0-9]{8}-[0-9]{6}$' | sort -r | tail -n "+$((KEEP_IMAGES + 1))" \
    | while read -r old; do
        "$ENGINE" rmi "$SITE_IMAGE:$old" >/dev/null 2>&1 || true
    done

exit "$final_status"
