#!/usr/bin/env bash
#
# rust2xml_web.sh — run the search page `rust2xml-web` behind
# https://mediupdatexml.oddb.org/suche/ (Apache proxies /suche/ to $BIND).
#
#   rust2xml_web.sh start     start it unless it is running
#   rust2xml_web.sh restart   stop, then start
#   rust2xml_web.sh ensure    install a newly built binary (restart), else start if down
#   rust2xml_web.sh stop | status
#
# run_artikelstamm.sh calls `ensure` after every nightly build; cron's
# @reboot line calls `start`. The server opens the database read-only per
# request, so a database replaced by rename is picked up without a restart.
#
# Environment:
#   REPO_DIR          rust2xml checkout   (default /home/zdavatz/software/rust2xml)
#   WEB_DIR           installed binary + pid file (default ~/rust2xml/web)
#   RUST2XML_DB       the published database
#   RUST2XML_WEB_BIND (default 127.0.0.1:3020)
#   RUST2XML_WEB_LOG  (default /home/zdavatz/oddb2xml-state/rust2xml_web.log)
set -euo pipefail

REPO_DIR="${REPO_DIR:-/home/zdavatz/software/rust2xml}"
WEB_DIR="${WEB_DIR:-$HOME/rust2xml/web}"
DB="${RUST2XML_DB:-/home/zdavatz/oddb2xml/artikelstamm/rust2xml/rust2xml.sqlite}"
BIND="${RUST2XML_WEB_BIND:-127.0.0.1:3020}"
LOG="${RUST2XML_WEB_LOG:-/home/zdavatz/oddb2xml-state/rust2xml_web.log}"
BIN="$WEB_DIR/rust2xml-web"
PIDFILE="$WEB_DIR/rust2xml-web.pid"
BUILT="$REPO_DIR/target/release/rust2xml-web"

log() { printf '%s rust2xml-web: %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*"; }

running() { [[ -f "$PIDFILE" ]] && kill -0 "$(cat "$PIDFILE")" 2>/dev/null; }

# Copy a newly built binary into place. Exit status 0 = it changed.
install_binary() {
  [[ -x "$BUILT" ]] || { log "no built binary at $BUILT"; return 1; }
  mkdir -p "$WEB_DIR"
  if cmp -s "$BUILT" "$BIN"; then
    return 1
  fi
  cp "$BUILT" "$BIN.neu" && mv "$BIN.neu" "$BIN"
  log "installed new binary"
  return 0
}

start() {
  if running; then
    log "already running (pid $(cat "$PIDFILE"))"
    return 0
  fi
  [[ -x "$BIN" ]] || install_binary || true
  [[ -x "$BIN" ]] || { log "ERROR: $BIN missing"; return 1; }
  [[ -s "$DB" ]] || { log "ERROR: database $DB missing"; return 1; }
  setsid nohup "$BIN" --db "$DB" --bind "$BIND" >> "$LOG" 2>&1 < /dev/null &
  echo $! > "$PIDFILE"
  sleep 1
  if curl -s -o /dev/null -w '%{http_code}' "http://$BIND/api/stand" | grep -q 200; then
    log "started (pid $(cat "$PIDFILE")) on $BIND"
  else
    log "ERROR: started but http://$BIND/api/stand does not answer 200"
    return 1
  fi
}

stop() {
  if running; then
    local pid
    pid=$(cat "$PIDFILE")
    kill "$pid"
    for _ in 1 2 3 4 5; do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
    log "stopped (pid $pid)"
  fi
  rm -f "$PIDFILE"
}

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  restart) stop; start ;;
  ensure)
    if install_binary; then stop; start; else start; fi ;;
  status)
    if running; then log "running (pid $(cat "$PIDFILE")) on $BIND"; else log "not running"; exit 1; fi ;;
  *) echo "usage: $0 {start|stop|restart|ensure|status}" >&2; exit 2 ;;
esac
