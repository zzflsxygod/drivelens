#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Stop hook: before Claude ends a turn, run the acceptance checks for what changed (scripts/check.sh --changed).
#   exit 0 → checks pass (or nothing to check), Claude may stop
#   exit 2 → checks fail, stderr goes back to Claude and it keeps working
# After 3 failed attempts on the same branch it lets Claude stop (so an impossible check can't loop forever)
# and says so loudly; CI runs the same script on the PR, so failing code still can't merge.
cd "${CLAUDE_PROJECT_DIR:-$(git rev-parse --show-toplevel)}" || exit 2
[ -x scripts/check.sh ] || { echo "on-stop: scripts/check.sh is missing or not executable" >&2; exit 2; }

STATE=.claude/.stop-check-state   # gitignored: "<fingerprint> <failures>"
fp="$( { git rev-parse HEAD; git diff HEAD; git ls-files --others --exclude-standard | xargs -r sha1sum 2>/dev/null; } | sha1sum | cut -c1-16)"
read -r last_fp fails < "$STATE" 2>/dev/null || { last_fp=""; fails=0; }
[ "$last_fp" = "$fp" ] && [ "${fails:-0}" = pass ] && exit 0   # nothing changed since the last green run

out="$(timeout 540 scripts/check.sh --changed 2>&1)"; rc=$?
if [ $rc = 0 ]; then echo "$fp pass" > "$STATE"; exit 0; fi

[[ "${fails:-0}" =~ ^[0-9]+$ ]] || fails=0
fails=$((fails + 1)); echo "$fp $fails" > "$STATE"
{
  echo "$out" | tail -n 60
  [ $rc = 124 ] && echo "on-stop: scripts/check.sh timed out after 9 minutes"
} >&2
if [ $fails -ge 3 ]; then
  echo "on-stop: acceptance checks still FAIL after $fails attempts. Stopping anyway: tell the user exactly what fails; do not claim the work is done." >&2
  exit 0
fi
echo "on-stop: acceptance checks failed (attempt $fails/3). Fix the code, not the checks." >&2
exit 2
