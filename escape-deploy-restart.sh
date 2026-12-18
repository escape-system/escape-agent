#!/bin/bash
# Deploys /root/escape-agent/target/release/escape-agent by restarting escape-agent.service.
# Runs inside its own transient systemd unit so the service restart cannot kill it.
# Rolls back to /root/escape-agent/opencode.prev (or escape-agent.prev) if the new binary does not come up healthy.
set -u
LOG=/tmp/escape-agent-deploy.log
exec >>"$LOG" 2>&1
echo "=== deploy start $(date -Is) ==="

SERVICE=escape-agent.service
BIN=/root/escape-agent/target/release/escape-agent
INSTALL_BIN=/usr/local/bin/escape-agent
PREV=/root/escape-agent/escape-agent.prev
PORT=8788
CHECK=/tmp/deploycheck

PW=$(sed -n 's/^ESCAPE_SERVER_PASSWORD=//p' /etc/escape-agent.env 2>/dev/null | head -1 | tr -d '"'"'"'')
if [ -z "${PW:-}" ]; then
  PW=$(sed -n 's/^ESCAPE_PASSWORD=//p' /etc/escape-agent.env 2>/dev/null | head -1 | tr -d '"'"'"'')
fi

auth() { if [ -n "${PW:-}" ]; then curl -sS -u "escape:$PW" "$@"; else curl -sS "$@"; fi; }

health() {
  local i code
  for i in $(seq 60); do
    code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${PORT}/" 2>/dev/null)
    if [ "$code" = "200" ] || [ "$code" = "401" ]; then
      echo "health: http ${code} after ${i}s"
      return 0
    fi
    sleep 1
  done
  echo "health: FAILED after 60s (last http '${code:-none}')"
  return 1
}

# Proves the fs wire fix is actually live in the running binary.
fscheck() {
  local body
  rm -rf "$CHECK"; mkdir -p "$CHECK/nested/dir" || return 1
  printf 'hello' > "$CHECK/nested/dir/file.txt" || return 1
  body=$(auth "http://127.0.0.1:${PORT}/api/fs/list?path=nested/dir&location%5Bdirectory%5D=${CHECK}") || return 1
  echo "fs body: ${body}"
  echo "$body" | grep -q '"absolute"' || { echo "fscheck: no absolute field"; return 1; }
  echo "$body" | grep -q '"path":"nested/dir/file.txt"' || { echo "fscheck: path not relative"; return 1; }
  echo "fscheck: OK (relative path + absolute present)"
  return 0
}

prove() {
  health || return 1
  fscheck || return 1
  return 0
}

echo "before: unit=$(systemctl is-active "$SERVICE") mainpid=$(systemctl show -p MainPID --value "$SERVICE") bin=$(stat -c '%y %s' "$BIN" 2>/dev/null)"
echo "rollback binary: $(stat -c '%y %s' "$PREV" 2>/dev/null)"
sleep "${DEPLOY_DELAY:-90}"
echo "delay done $(date -Is), restarting"

if [ -x "$BIN" ]; then
  install -m 0755 "$BIN" "${INSTALL_BIN}.new" && mv -f "${INSTALL_BIN}.new" "$INSTALL_BIN"
  echo "install exit=$?"
fi

systemctl restart "$SERVICE"
echo "restart exit=$?"
sleep 2

if prove; then
  MAIN=$(systemctl show -p MainPID --value "$SERVICE")
  echo "RESTART_OK $(date -Is) mainpid=$MAIN"
  echo "running exe: $(readlink -f "/proc/$MAIN/exe" 2>/dev/null)"
  echo "running size: $(stat -c '%s' "$INSTALL_BIN" 2>/dev/null)"
  echo "=== deploy end $(date -Is) status=OK ==="
  rm -rf "$CHECK"
  exit 0
fi

echo "RESTART_FAILED — rolling back to $PREV"
if [ -f "$PREV" ]; then
  cp -a "$PREV" "$BIN"
  install -m 0755 "$PREV" "${INSTALL_BIN}.new" && mv -f "${INSTALL_BIN}.new" "$INSTALL_BIN"
  echo "rollback copy exit=$?"
  systemctl restart "$SERVICE"
  echo "rollback restart exit=$?"
  sleep 2
  if health; then
    echo "ROLLBACK_OK $(date -Is) mainpid=$(systemctl show -p MainPID --value "$SERVICE")"
    echo "=== deploy end $(date -Is) status=ROLLED_BACK ==="
    rm -rf "$CHECK"
    exit 1
  fi
  echo "ROLLBACK_ALSO_FAILED — service is DOWN, manual intervention required"
  echo "=== deploy end $(date -Is) status=DOWN ==="
  rm -rf "$CHECK"
  exit 2
fi
echo "NO_ROLLBACK_BINARY at $PREV — service may be DOWN"
echo "=== deploy end $(date -Is) status=DOWN_NO_BACKUP ==="
rm -rf "$CHECK"
exit 3
