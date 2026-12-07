#!/usr/bin/env bash
# Test rounded box face rendering (box borders with rounded corners)
# Usage: ./test/neomacs/run-rounded-box-test.sh
#
# What this tests:
# - Rounded box face border rendering
# - Box face corner radius and styling
# - Box face color and width attributes
#
# Interactions: wait for rendering, take screenshot, check log.

set -e

cd "$(dirname "$0")/../.."

LOG=/tmp/rounded-box-test.log
SCREENSHOT=/tmp/rounded-box-screenshot.png
TEST_NAME="Rounded Box"

echo "=== $TEST_NAME Test ==="
echo "Starting Neomacs..."

RUST_LOG=neomacs_display=debug DISPLAY=:0 ./target/release-fast/neomacs -Q \
    -l test/neomacs/neomacs-rounded-box-test.el >"$LOG" 2>&1 &
EMACS_PID=$!

echo "Neomacs PID: $EMACS_PID"
echo "Waiting for window to appear..."
sleep 5

# Find Neomacs window
WIN_ID=$(DISPLAY=:0 xdotool search --class "neomacs" 2>/dev/null | head -1)
if [ -z "$WIN_ID" ]; then
    echo "ERROR: Could not find Neomacs window"
    kill $EMACS_PID 2>/dev/null || true
    exit 1
fi

echo "Found window: $WIN_ID"
DISPLAY=:0 xdotool getwindowgeometry "$WIN_ID"

# Activate window
echo "Activating window..."
DISPLAY=:0 xdotool windowactivate --sync "$WIN_ID"
sleep 1

# Wait for rounded box rendering to complete
echo ""
echo "=== Waiting 5 seconds for rounded box rendering ==="
sleep 5

# Take screenshot
echo ""
echo "=== Taking screenshot ==="
if command -v import &>/dev/null; then
    DISPLAY=:0 import -window "$WIN_ID" "$SCREENSHOT" 2>/dev/null || true
    if [ -f "$SCREENSHOT" ]; then
        echo "Screenshot saved: $SCREENSHOT"
    else
        echo "Screenshot capture failed (non-fatal)"
    fi
else
    echo "Skipping screenshot (ImageMagick 'import' not available)"
fi

# Check logs for errors
echo ""
echo "=== Checking log entries ==="
if [ -f "$LOG" ]; then
    PANIC_COUNT=$(grep -ci "panic" "$LOG" 2>/dev/null || true)
    ERROR_COUNT=$(grep -ci "error" "$LOG" 2>/dev/null || true)

    if [ "$PANIC_COUNT" -gt 0 ]; then
        echo "WARNING: $PANIC_COUNT PANIC entries found!"
        grep -i "panic" "$LOG" | tail -5
    else
        echo "No PANIC entries detected."
    fi

    if [ "$ERROR_COUNT" -gt 0 ]; then
        echo "WARNING: $ERROR_COUNT ERROR entries found:"
        grep -i "error" "$LOG" | tail -10
    else
        echo "No ERROR entries detected."
    fi
else
    echo "Log file not found."
fi

# Cleanup
echo ""
echo "Stopping Neomacs..."
kill $EMACS_PID 2>/dev/null || true
wait $EMACS_PID 2>/dev/null || true

# Summary
echo ""
echo "=== $TEST_NAME Test Summary ==="
if [ "$PANIC_COUNT" -gt 0 ]; then
    echo "RESULT: PANICS DETECTED - check log"
    exit 1
elif [ "$ERROR_COUNT" -gt 0 ]; then
    echo "RESULT: ERRORS DETECTED - check log for details"
    exit 1
else
    echo "RESULT: No panics or errors detected"
fi
echo "Full log at: $LOG"
[ -f "$SCREENSHOT" ] && echo "Screenshot at: $SCREENSHOT"
