#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/verify-interrupt-matrix.sh [--full | --live | -h | --help]

Runs the non-intrusive 3-layer ClipboardX "interrupt & out-of-order" matrix:
  (default)  Zero mouse/screen/focus takeover: fmt, clippy, architecture axioms,
             Layer 1 FSM fuzz matrix, Layer 2 headless GPUI interrupt & sticker tests.
  --full     Runs all default checks plus full headless `cargo test --workspace`.
  --live     Launches the real `--smoke-test` binary (no mouse takeover; may briefly focus).
  -h, --help Show this help message.
EOF
}

MODE="default"
case "${1:-}" in
  "")
    MODE="default"
    ;;
  --full)
    MODE="full"
    ;;
  --live)
    MODE="live"
    ;;
  -h|--help)
    usage
    exit 0
    ;;
  *)
    echo "Unknown argument: $1" >&2
    usage >&2
    exit 2
    ;;
esac

TOTAL_START="$(date +%s)"

run_stage() {
  local title="$1"
  shift
  local start
  start="$(date +%s)"
  echo
  echo "==> ${title}"
  "$@"
  local end
  end="$(date +%s)"
  echo "    [OK] ${title} ($((end - start))s)"
}

if [[ "${MODE}" == "live" ]]; then
  echo "WARNING: 即将启动真实 --smoke-test 进程（不会占用或移动鼠标，可能短暂创建窗口并切换焦点）。"
  run_stage "Live smoke test (--smoke-test)" cargo run -p cbx-app --bin clipboardx -- --smoke-test
  TOTAL_END="$(date +%s)"
  echo
  echo "ALL DONE (live) in $((TOTAL_END - TOTAL_START))s"
  exit 0
fi

run_stage "1/6 Format check (cargo fmt)" cargo fmt --all -- --check
run_stage "2/6 Clippy (-D warnings)" cargo clippy --workspace --all-targets -- -D warnings
run_stage "3/6 Architecture axioms" cargo test -p cbx-model --test architecture_axioms
run_stage "4/6 Layer 1: FSM seeded fuzz & round-trip matrix" cargo test -p cbx-shell-fsm --test interrupt_matrix_fuzz
run_stage "5/6 Layer 2: Headless GPUI interrupt matrix" cargo test -p cbx-app --bin clipboardx -- interrupt_matrix -- --test-threads=1
run_stage "6/6 Layer 2: Headless GPUI sticker regression suite" cargo test -p cbx-app --bin clipboardx -- sticker -- --test-threads=1

if [[ "${MODE}" == "full" ]]; then
  run_stage "Extra: Full workspace headless tests" cargo test --workspace
fi

TOTAL_END="$(date +%s)"
echo
echo "ALL PASSED (${MODE}) in $((TOTAL_END - TOTAL_START))s — zero mouse/screen disturbance."
