#!/bin/sh
# collect_logs.sh - 1-step, privacy-safe USB diagnostic collector for addioCable (Gen5W_L Linux 4.1).
# Usage: sh /path/to/collect_logs.sh <usb_root>
#
# Collects system summary, addioCable logs, DLT extracts, and kernel/crash info,
# automatically redacting Wi-Fi passwords/PSKs, MAC addresses (preserving OUI + last byte),
# VINs, and HFP phone numbers, then writes:
#   - <usb_root>/addioCable-bugreport.txt  (single self-contained file for GitHub Issues)
#   - <usb_root>/addioCable-logs.tar.gz    (full redacted archive)
#   - <usb_root>/collected/ & diag/        (redacted copies for backward compatibility)
#   - <usb_root>/LOGS-READY.txt            (written last after sync)

# ---- Secret discovery (RAM only; never printed or saved) -----------------------------------
RW_OM="${COLLECT_RW_OM:-/rw_data/om}"
RUN_DIR="${COLLECT_RUN_DIR:-/run/iap2bt}"
LOG_DATA="${COLLECT_LOG_DATA:-/log_data}"
ETC_DIR="${COLLECT_ETC_DIR:-/etc}"
APP_DIR="${COLLECT_APP_DIR:-/app}"

ADDIO_SECRETS=""
add_secret() {
	_s=$(printf '%s' "$1" | tr -d '\r\n')
	[ "${#_s}" -ge 4 ] || return 0
	case "
$ADDIO_SECRETS
" in
		*"
$_s
"*) return 0 ;;
	esac
	if [ -z "$ADDIO_SECRETS" ]; then
		ADDIO_SECRETS="$_s"
	else
		ADDIO_SECRETS="$ADDIO_SECRETS
$_s"
	fi
}

[ -f "$RW_OM/iap2/ap.psk" ] && add_secret "$(head -n 1 "$RW_OM/iap2/ap.psk" 2>/dev/null)"
[ -f "$RW_OM/iap2/AP.txt" ] && add_secret "$(head -n 1 "$RW_OM/iap2/AP.txt" 2>/dev/null)"
if [ -f "$RUN_DIR/aa.env" ]; then
	_p=$(sed -n 's/^psk=//p' "$RUN_DIR/aa.env" 2>/dev/null | head -n 1)
	[ -n "$_p" ] && add_secret "$_p"
fi
if [ -f "$RW_OM/iap2/wpa5.conf" ]; then
	_p=$(sed -n 's/^[[:space:]]*wpa_passphrase=//p' "$RW_OM/iap2/wpa5.conf" 2>/dev/null | head -n 1)
	[ -n "$_p" ] && add_secret "$_p"
fi
for _cf in "$RW_OM/iap2/boot.conf" "$RW_OM/iap2/boot-ap.conf"; do
	[ -f "$_cf" ] || continue
	_p=$(sed -n \
		-e 's/^[[:space:]]*wpa_passphrase="*\([^"]*\)"*$/\1/p' \
		-e 's/^[[:space:]]*passphrase="*\([^"]*\)"*$/\1/p' \
		-e 's/^[[:space:]]*wpa_psk="*\([^"]*\)"*$/\1/p' \
		-e 's/^[[:space:]]*psk="*\([^"]*\)"*$/\1/p' "$_cf" 2>/dev/null | head -n 1)
	[ -n "$_p" ] && add_secret "$_p"
done
# ---- Privacy & secret redaction helper (POSIX / BusyBox 1.23 awk compatible: no {m,n}) -----
redact_stream() {
	ADDIO_SECRETS="$ADDIO_SECRETS" awk '
	BEGIN {
		n_sec = split(ENVIRON["ADDIO_SECRETS"], sec, "\n")
		for (i = 32; i < 127; i++) ord[sprintf("%c", i)] = sprintf("%02x", i)
		for (i = n_sec; i >= 1; i--) {
			h = to_hex(sec[i])
			if (length(sec[i]) < 4 || h == "") continue
			sec[++n_sec] = h
			sec[++n_sec] = toupper(h)
		}
		hx = "[0-9A-Fa-f][0-9A-Fa-f]"
		mac_re = hx ":" hx ":" hx ":" hx ":" hx ":" hx
		mac_us_re = hx "_" hx "_" hx "_" hx "_" hx "_" hx
		mac_hy_re = hx "-" hx "-" hx "-" hx "-" hx "-" hx
		mac_sp_re = hx " " hx " " hx " " hx " " hx " " hx
		hex12_re = hx hx hx hx hx hx
		dbyte = "[0-9][0-9]?[0-9]?"
		cs = ",[[:space:]]*"
		dec_arr_re = "\\[[[:space:]]*" dbyte cs dbyte cs dbyte cs dbyte cs dbyte cs dbyte "[[:space:]]*\\]"
		vc = "[A-HJ-NPR-Z0-9]"
		vin_re = "(K[MN][A-Z0-9]|U[56]Y|TMA|NLH|NLJ|5N[MPT]|5X[XY]|3KP|7YA|MAL|MZB|LBE|LJD|Z94|XWE|9BH)" vc vc vc vc vc vc vc vc vc vc vc vc vc vc
		qstr = "\"([^\"\\\\]|\\\\.)*\""
		sqstr = "\047[^\047]*\047"
	}
	function replace_literal(str, pat, rep,    idx, out, plen) {
		plen = length(pat)
		if (plen == 0) return str
		out = ""
		while ((idx = index(str, pat)) > 0) {
			out = out substr(str, 1, idx - 1) rep
			str = substr(str, idx + plen)
		}
		return out str
	}
	function trim_ws(s) {
		sub(/^[[:space:]]+/, "", s)
		sub(/[[:space:]]+$/, "", s)
		return s
	}
	function mask_sep_macs(str, re, sep,    out, m, pre, post, ok) {
		out = ""
		while (match(str, re)) {
			m = substr(str, RSTART, RLENGTH)
			pre = (RSTART > 1) ? substr(str, RSTART - 1, 1) : ""
			post = substr(str, RSTART + RLENGTH, 1)
			ok = 1
			if (pre ~ /[0-9A-Fa-f]/ || post ~ /[0-9A-Fa-f]/) ok = 0
			if (ok && pre == sep && RSTART >= 3 && substr(str, RSTART - 2, 2) ~ ("^" hx "$")) ok = 0
			if (ok && post == sep && substr(str, RSTART + RLENGTH + 1, 2) ~ ("^" hx "$")) ok = 0
			if (ok) {
				out = out substr(str, 1, RSTART - 1) substr(m, 1, 8) sep "xx" sep "xx" sep substr(m, 16, 2)
			} else {
				out = out substr(str, 1, RSTART + RLENGTH - 1)
			}
			str = substr(str, RSTART + RLENGTH)
		}
		return out str
	}
	function mask_dec_macs(str,    out, m, inner, nb, b, j, ok, ctx) {
		out = ""
		while (match(str, dec_arr_re)) {
			m = substr(str, RSTART, RLENGTH)
			ctx = (RSTART > 8) ? substr(str, RSTART - 8, 8) : substr(str, 1, RSTART - 1)
			inner = substr(m, 2, length(m) - 2)
			nb = split(inner, b, ",")
			ok = (nb == 6 && ctx !~ /angles[[:space:]]*$/)
			for (j = 1; j <= nb && ok; j++) {
				b[j] = trim_ws(b[j])
				if (b[j] == "" || (b[j] + 0) > 255) ok = 0
			}
			if (ok) {
				out = out substr(str, 1, RSTART - 1) "[" b[1] ", " b[2] ", " b[3] ", xx, xx, " b[6] "]"
			} else {
				out = out substr(str, 1, RSTART + RLENGTH - 1)
			}
			str = substr(str, RSTART + RLENGTH)
		}
		return out str
	}
	function to_hex(str,    out, j, c) {
		out = ""
		for (j = 1; j <= length(str); j++) {
			c = substr(str, j, 1)
			if (!(c in ord)) return ""
			out = out ord[c]
		}
		return out
	}
	# Raw messages in the bridge and shim logs hold the Wi-Fi password, phone name and song titles.
	# Keep only the iAP2 header and message id (15 bytes).
	function mask_hex_dump(str,    h, head) {
		if (str !~ /(TX len=|RX ch=|iap2sock [rt]x len=|bplist-hex:)/) return str
		if (!match(str, / [0-9A-Fa-f]+(\.\.)?[[:space:]]*$/)) return str
		head = substr(str, 1, RSTART)
		h = substr(str, RSTART + 1)
		sub(/[^0-9A-Fa-f]+$/, "", h)
		if (h !~ /^[Ff][Ff]5[5Aa]/) return head "<HEX-REDACTED>"
		if (length(h) <= 30) return str
		return head substr(h, 1, 30) "<HEX-REDACTED>"
	}
	function mask_hex12_macs(str,    out, m, h, low) {
		out = ""
		while (match(str, "(bt_mac=0x|bt_mac=|mac=0x|mac=|bssid=0x|bssid=|device_id=0x|device_id=|Device ID is 0x|ID: |[Bb][Dd]_?[Aa][Dd][Dd][Rr]([Ee][Ss][Ss])?[[:space:]]*[:=]?[[:space:]]*(0x)?)" hex12_re)) {
			m = substr(str, RSTART, RLENGTH)
			if (substr(str, RSTART + RLENGTH, 1) ~ /[0-9A-Fa-f]/) {
				out = out substr(str, 1, RSTART + RLENGTH - 1)
			} else {
				h = substr(m, length(m) - 11, 12)
				low = tolower(h)
				if (low == "000000000000" || low == "ffffffffffff") {
					out = out substr(str, 1, RSTART + RLENGTH - 1)
				} else {
					out = out substr(str, 1, RSTART - 1) substr(m, 1, length(m) - 12) substr(h, 1, 6) "xxxx" substr(h, 11, 2)
				}
			}
			str = substr(str, RSTART + RLENGTH)
		}
		return out str
	}
	# An IPv6 address made from the MAC holds all of it: fe80::1234:56ff:fe78:9abc is 10:34:56:78:9a:bc.
	# /proc/net/tcp6 writes a link-local address as 000080FE00000000 and 16 more digits.
	function mask_eui64(str,    out, m, k) {
		out = ""
		while (match(str, /[0-9A-Fa-f]+:[0-9A-Fa-f]*[Ff][Ff]:[Ff][Ee][0-9A-Fa-f][0-9A-Fa-f]:[0-9A-Fa-f]+/)) {
			k = RSTART
			m = substr(str, k, RLENGTH)
			out = out substr(str, 1, k - 1)
			str = substr(str, k + RLENGTH)
			sub(/:[Ff][Ee][0-9A-Fa-f][0-9A-Fa-f]:[0-9A-Fa-f]+$/, ":fexx:xxxx", m)
			out = out m
		}
		str = out str
		out = ""
		while ((k = index(str, "000080FE00000000")) > 0) {
			out = out substr(str, 1, k + 15)
			str = substr(str, k + 16)
			if (match(str, /^[0-9A-F]+/) && RLENGTH == 16) {
				out = out "xxxxxxxxxxxxxxxx"
				str = substr(str, 17)
			}
		}
		return out str
	}
	function mask_macs(str) {
		str = mask_eui64(str)
		str = mask_sep_macs(str, mac_re, ":")
		str = mask_sep_macs(str, mac_us_re, "_")
		str = mask_sep_macs(str, mac_hy_re, "-")
		if (str ~ /(P2P|Beacon|Probe|Action|EAPOL)/ && str ~ /hexdump\(len=[0-9]+\):/) {
			sub(/hexdump\(len=[0-9]+\):.*$/, "hexdump: <FRAME-HEX-REDACTED>", str)
		}
		if (str ~ /(P2P|hexdump|peer|BSSID|addr)/) {
			str = mask_sep_macs(str, mac_sp_re, " ")
		}
		str = mask_hex12_macs(str)
		str = mask_dec_macs(str)
		gsub(/(wps_uuid|uuid)[[:space:]]*=[[:space:]]*[0-9A-Fa-f-]+/, "uuid=<UUID-REDACTED>", str)
		gsub(/SerialNumber[[:space:]]*[:=][[:space:]]*[^[:space:],;]+/, "SerialNumber=<SERIAL-REDACTED>", str)
		return str
	}
	function mask_key_val(str, key_re, tag,    out, m, eqp, brp, q1, sq1, head) {
		out = ""
		while (match(str, key_re)) {
			m = substr(str, RSTART, RLENGTH)
			if (index(m, "Some(") > 0) {
				head = substr(m, 1, index(m, "Some(") + 4)
				out = out substr(str, 1, RSTART - 1) head "\"<" tag ">\")"
			} else if ((q1 = index(m, "\"")) > 0) {
				head = substr(m, 1, q1)
				out = out substr(str, 1, RSTART - 1) head "<" tag ">\""
			} else if ((sq1 = index(m, "\047")) > 0) {
				head = substr(m, 1, sq1)
				out = out substr(str, 1, RSTART - 1) head "<" tag ">\047"
			} else if ((brp = index(m, "[")) > 0) {
				head = substr(m, 1, brp)
				out = out substr(str, 1, RSTART - 1) head "<" tag ">]"
			} else if ((eqp = index(m, "=")) > 0 || (eqp = index(m, ":")) > 0) {
				head = substr(m, 1, eqp)
				out = out substr(str, 1, RSTART - 1) head " <" tag ">"
			} else {
				out = out substr(str, 1, RSTART - 1) "<" tag ">"
			}
			str = substr(str, RSTART + RLENGTH)
		}
		return out str
	}
	function mask_nav(str,    val_re, road_k, dest_k, desc_k) {
		# 1. Exact iap2bt hud.rs log formats (0x5201, 0x5202, 0x5204)
		gsub("after Some\\(" qstr "\\)", "after Some(\"<ROAD-REDACTED>\")", str)
		gsub("road Some\\(" qstr "\\)", "road Some(\"<ROAD-REDACTED>\")", str)
		gsub("destination Some\\(" qstr "\\)", "destination Some(\"<DEST-REDACTED>\")", str)
		if (str ~ /hud: lane set #[0-9]+/) {
			gsub("Some\\(" qstr "\\)$", "Some(\"<DESC-REDACTED>\")", str)
		}
		# 2. Structured snake_case & CamelCase road / destination / maneuver description fields
		val_re = "(Some\\(" qstr "\\)|" qstr "|" sqstr "|\\[[^]]*\\])"
		road_k = "([Cc]urrent_?[Rr]oad_?[Nn]ame|[Aa]fter_?[Mm]aneuver_?[Rr]oad_?[Nn]ame|[Nn]ext_?[Rr]oad_?[Nn]ame|[Tt]urn_?[Rr]oad_?[Nn]ame|[Rr]oad_?[Nn]ame|[Ss]treet_?[Nn]ame|road|street|toward)"
		dest_k = "([Dd]estination_?[Nn]ame|[Dd]est_?[Nn]ame|destination|dest)"
		desc_k = "([Mm]aneuver_?[Dd]escription|[Ll]ane_?[Gg]uidance_?[Dd]escription|[Ll]ane_?[Dd]escription|[Tt]urn_?[Dd]escription|[Ss]tep_?[Dd]escription|maneuver_text|instruction|description|desc)"
		str = mask_key_val(str, road_k "[[:space:]]*[:=][[:space:]]*" val_re, "ROAD-REDACTED")
		str = mask_key_val(str, road_k "\\[[^]]+\\]", "ROAD-REDACTED")
		str = mask_key_val(str, dest_k "[[:space:]]*[:=][[:space:]]*" val_re, "DEST-REDACTED")
		str = mask_key_val(str, dest_k "\\[[^]]+\\]", "DEST-REDACTED")
		str = mask_key_val(str, desc_k "[[:space:]]*[:=][[:space:]]*" val_re, "DESC-REDACTED")
		str = mask_key_val(str, desc_k "\\[[^]]+\\]", "DESC-REDACTED")
		# 3. Unquoted DLT / prose lines for explicit CamelCase / snake_case navigation fields
		str = mask_key_val(str, "([Cc]urrent_?[Rr]oad_?[Nn]ame|[Aa]fter_?[Mm]aneuver_?[Rr]oad_?[Nn]ame|[Rr]oad_?[Nn]ame|[Ss]treet_?[Nn]ame)[[:space:]]*[:=][[:space:]]*[^[:space:]\"\047\\[,;\\r\\n][^,;\\}\\r\\n]*", "ROAD-REDACTED")
		str = mask_key_val(str, "([Dd]estination_?[Nn]ame|[Dd]est_?[Nn]ame)[[:space:]]*[:=][[:space:]]*[^[:space:]\"\047\\[,;\\r\\n][^,;\\}\\r\\n]*", "DEST-REDACTED")
		str = mask_key_val(str, "([Mm]aneuver_?[Dd]escription|[Ll]ane_?[Gg]uidance_?[Dd]escription|[Tt]urn_?[Dd]escription)[[:space:]]*[:=][[:space:]]*[^[:space:]\"\047\\[,;\\r\\n][^\\}\\r\\n]*", "DESC-REDACTED")
		# 4. CAN-TP UTF-16LE cluster street-name frames in DLT (0x6E7 Gen3, 0x49B Classic 2D)
		if (str ~ /MMUS.*WRITE Data/ && (str ~ /06 e7/ || str ~ /04 9b/)) {
			sub(/06 e7.*$/, "06 e7 <CANTP-ROAD-REDACTED>", str)
			sub(/04 9b.*$/, "04 9b <CANTP-ROAD-REDACTED>", str)
		}
		return str
	}
	{
		line = $0
		for (i = 1; i <= n_sec; i++) {
			if (length(sec[i]) >= 4 && index(line, sec[i]) > 0) {
				line = replace_literal(line, sec[i], "<PSK-REDACTED>")
			}
		}
		# The most common line of iap2bt.log holds nothing but a time, a message id and a size:
		# with no secret in it (above), it needs none of the filters below.
		if (line ~ /^[[:space:]]*\[ *[0-9]+\.[0-9]+\] (tunnel )?iAP2 <- 0x[0-9A-F][0-9A-F][0-9A-F][0-9A-F] \([0-9]+ bytes\)$/) {
			print line
			next
		}
		if (line ~ /^[0-9][0-9]:[0-9][0-9]:[0-9][0-9](\.[0-9]+)?  (RX   0x[0-9A-Fa-f]+ |TX   0x[0-9A-Fa-f]+ |MCU[<>] )[0-9A-Fa-f ]+$/) {
			if (line ~ /  TX   0x0*(6[Ee]7|49[Bb])  /) {
				sub(/  [0-9A-Fa-f][0-9A-Fa-f]( [0-9A-Fa-f][0-9A-Fa-f])*$/, "  <CANTP-ROAD-REDACTED>", line)
			} else if (line ~ /  MCU> .* (06 [Ee]7|04 9[Bb]) /) {
				sub(/06 [Ee]7 .*$/, "06 e7 <CANTP-ROAD-REDACTED>", line)
				sub(/04 9[Bb] .*$/, "04 9b <CANTP-ROAD-REDACTED>", line)
			}
			print line
			next
		}
		gsub(/wpa_passphrase[[:space:]]*=[[:space:]]*"[^"]*"/, "wpa_passphrase=\"<PSK-REDACTED>\"", line)
		gsub(/wpa_passphrase[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "wpa_passphrase=<PSK-REDACTED>", line)
		gsub(/passphrase[[:space:]]*=[[:space:]]*"[^"]*"/, "passphrase=\"<PSK-REDACTED>\"", line)
		gsub(/passphrase[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "passphrase=<PSK-REDACTED>", line)
		gsub(/passphrase[[:space:]]*:[[:space:]]*"[^"]*"/, "passphrase: \"<PSK-REDACTED>\"", line)
		gsub(/psk[[:space:]]*=[[:space:]]*"[^"]*"/, "psk=\"<PSK-REDACTED>\"", line)
		gsub(/psk[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "psk=<PSK-REDACTED>", line)
		gsub(/PSK[[:space:]]*=[[:space:]]*"[^"]*"/, "PSK=\"<PSK-REDACTED>\"", line)
		gsub(/PSK[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "PSK=<PSK-REDACTED>", line)
		gsub(/ap_vendor_elements[[:space:]]*=[[:space:]]*"?[0-9A-Fa-f]+"?/, "ap_vendor_elements=<CARPLAY-IE-REDACTED>", line)
		gsub(/(add_ie|del_ie)[[:space:]]+[0-9]+[[:space:]]+[0-9]+[[:space:]]+00:[Aa]0:40[[:space:]]+[0-9A-Fa-f]+/, "add_ie <CARPLAY-IE-REDACTED>", line)
		gsub(/ chars \047.*\.\.\.\047 from /, " chars from ", line)
		line = mask_hex_dump(line)
		line = mask_macs(line)
		line = mask_nav(line)
		gsub(vin_re, "<VIN-REDACTED>", line)
		gsub(/ATD[0-9+*#]+/, "ATD<PHONE-REDACTED>", line)
		gsub(/\+CLIP:[[:space:]]*"[^"]*"/, "+CLIP: \"<PHONE-REDACTED>\"", line)
		print line
	}
	'
}

if [ "${1:-}" = "--redact-stdin" ]; then
	redact_stream
	exit 0
fi

POPUP_ONLY=0
if [ "${1:-}" = "--popup-only" ]; then
	POPUP_ONLY=1
	shift
fi

USB=${1:-}
if [ -z "$USB" ] || [ ! -d "$USB" ]; then
	echo "usage: $0 [--popup-only] <usb_root>" >&2
	exit 1
fi

# Per-file + directory fsync helper: Gen5W_L mounts exFAT sticks via Tuxera texfat.ko, where
# super_operations::sync_fs (invoked by bare `sync`) neither commits per-file ValidDataLength
# under truncate_lock nor calls exfat_io_barrier (`blkdev_issue_flush` / USB SCSI SYNCHRONIZE CACHE),
# leaving large newly written files (addioCable-bugreport.txt, addioCable-logs.tar.gz, collected/*)
# zero-filled if the stick is unplugged right after the popup. `fsync(2)` (`exfat_fsync`) does both.
usb_fsync() {
	sync 2>/dev/null || true
	_used_fs=0
	for _cand in "$USB/iap2/iap2vs" "$RW_OM/b/iap2vs" "$RW_OM/iap2/iap2vs" "$USB/iap2/iap2bt" "$RW_OM/b/iap2bt" "$RW_OM/iap2/iap2bt"; do
		[ -f "$_cand" ] || continue
		_run_bin="$_cand"
		case "$_cand" in
			"$USB"/*)
				cp -f "$_cand" /tmp/.addio-fsync.$$ 2>/dev/null && chmod 755 /tmp/.addio-fsync.$$ 2>/dev/null && _run_bin="/tmp/.addio-fsync.$$" || continue
				;;
			*)
				[ -x "$_cand" ] || continue
				;;
		esac
		if "$_run_bin" fsync "$@" >/dev/null 2>&1; then
			_used_fs=1
		fi
		case "$_run_bin" in /tmp/.addio-fsync.*) rm -f "$_run_bin" 2>/dev/null || true ;; esac
		[ "$_used_fs" = "1" ] && break
	done
	if [ "$_used_fs" != "1" ]; then
		for _p in "$@"; do
			[ -f "$_p" ] && dd if=/dev/null of="$_p" conv=notrunc,fsync >/dev/null 2>&1 || true
		done
	fi
	sync 2>/dev/null || true
}

show_popup() {
	[ "${COLLECT_NO_POPUP:-0}" = "1" ] && return 0
	command -v dbus-send >/dev/null 2>&1 || return 0
	[ -f /tmp/session_appmgr.env ] && . /tmp/session_appmgr.env 2>/dev/null || true
	[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || DBUS_SESSION_BUS_ADDRESS=$(cat /tmp/session_appmgr 2>/dev/null)
	if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
		for _sp in $(pidof NotificationManager ApplicationManager AppHomeScreen 2>/dev/null); do
			[ -r "/proc/$_sp/environ" ] || continue
			DBUS_SESSION_BUS_ADDRESS=$(tr '\0' '\n' < "/proc/$_sp/environ" 2>/dev/null | sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p' | head -n 1)
			[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && break
		done
	fi
	[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || return 0
	export DBUS_SESSION_BUS_ADDRESS

	_lang="en"
	if [ -f "$RW_OM/iap2/lang.conf" ]; then
		_l=$(sed -n 's/^[[:space:]]*\(LANG=\)*\([a-zA-Z]*\).*/\2/p' "$RW_OM/iap2/lang.conf" 2>/dev/null | head -n 1 | tr 'A-Z' 'a-z')
		[ -n "$_l" ] && _lang="$_l"
	elif [ -f /rw_data/ioniqapp/settings.conf ]; then
		_l=$(sed -n 's/^LANG=\([a-zA-Z]*\).*/\1/p' /rw_data/ioniqapp/settings.conf 2>/dev/null | head -n 1 | tr 'A-Z' 'a-z')
		[ -n "$_l" ] && _lang="$_l"
	fi

	if [ -s "$USB/ioniqApp-bugreport.txt" ]; then
		case "$_lang" in
			de*)
				_T="addioCable + IONIQ Tools - Logs bereit"
				_B="Beide Diagnoseberichte auf USB gespeichert (Passwoerter & private Daten entfernt). USB-Stick kann abgezogen werden."
				;;
			fr*)
				_T="addioCable + IONIQ Tools - Logs prêts"
				_B="Les deux rapports ont été enregistrés sur USB (mots de passe et données privées supprimés). Vous pouvez retirer la clé USB."
				;;
			it*)
				_T="addioCable + IONIQ Tools - Log pronti"
				_B="Entrambi i report diagnostici salvati su USB (password e dati privati rimossi). Puoi rimuovere la chiavetta USB."
				;;
			sv*)
				_T="addioCable + IONIQ Tools - Loggar klara"
				_B="Båda diagnosrapporterna sparade på USB (lösenord och privat info borttagna). Du kan ta ut USB-minnet."
				;;
			tr*)
				_T="addioCable + IONIQ Tools - Günlükler Hazır"
				_B="Her iki tanılama raporu da USB'ye kaydedildi (parolalar ve kişisel veriler gizlendi). USB belleği çıkarabilirsiniz."
				;;
			pl*)
				_T="addioCable + IONIQ Tools - logi gotowe"
				_B="Oba raporty zapisano na USB (bez haseł i danych prywatnych). Możesz wyjąć pendrive."
				;;
			es*)
				_T="addioCable + IONIQ Tools - Registros listos"
				_B="Ambos informes de diagnóstico guardados en USB (sin contraseñas ni datos privados). Ya puedes retirar la memoria USB."
				;;
			*)
				_T="addioCable + IONIQ Tools - Logs Ready"
				_B="Both diagnostic reports saved to USB (passwords & private info removed). Safe to unplug USB stick."
				;;
		esac
	else
		case "$_lang" in
			de*)
				_T="addioCable - Logs bereit"
				_B="Diagnosebericht auf USB gespeichert (Passwoerter & private Daten entfernt). Sie koennen den USB-Stick jetzt abziehen."
				;;
			fr*)
				_T="addioCable - Logs prêts"
				_B="Rapport de diagnostic enregistré sur USB (mots de passe et données privées supprimés). Vous pouvez retirer la clé USB."
				;;
			it*)
				_T="addioCable - Log pronti"
				_B="Report diagnostico salvato su USB (password e dati privati rimossi). Puoi rimuovere la chiavetta USB."
				;;
			sv*)
				_T="addioCable - Loggar klara"
				_B="Diagnosrapport sparad på USB (lösenord och privat info borttagna). Du kan ta ut USB-minnet nu."
				;;
			tr*)
				_T="addioCable - Günlükler Hazır"
				_B="Tanılama raporu USB'ye kaydedildi (parolalar ve kişisel veriler gizlendi). USB belleği şimdi çıkarabilirsiniz."
				;;
			pl*)
				_T="addioCable - logi gotowe"
				_B="Raport zapisano na USB (bez haseł i danych prywatnych). Możesz wyjąć pendrive."
				;;
			es*)
				_T="addioCable - Registros listos"
				_B="Informe de diagnóstico guardado en USB (sin contraseñas ni datos privados). Ya puedes retirar la memoria USB."
				;;
			*)
				_T="addioCable - Logs Ready"
				_B="Diagnostic report saved to USB (passwords & private info removed). You can unplug the USB stick now."
				;;
		esac
	fi
	_MS=10000
	_le() { echo "$(($1 & 255)),$(($1 >> 8 & 255)),$(($1 >> 16 & 255)),$(($1 >> 24 & 255))"; }
	_bytes() { printf %s "$1" | od -An -v -tu1 | tr -s ' \n' ',' | sed 's/^,//; s/,$//'; }

	_p="$(_le 1),$(_le 1),$(_le 0),$(_le 2001),$(_le "$_MS"),$(_le "$(printf %s "$_T" | wc -c)"),$(_le "$(printf %s "$_B" | wc -c)"),$(_le 1),$(_le 0),$(_le 0)"
	_tb=$(_bytes "$_T"); _bb=$(_bytes "$_B")
	[ -n "$_tb" ] && _p="$_p,$_tb"
	[ -n "$_bb" ] && _p="$_p,$_bb"

	dbus-send --session --print-reply --reply-timeout=2000 \
		--dest=com.lge.hkmc.avn.appfunc.NotificationManager \
		/com/lge/hkmc/avn/appfunc/notification \
		com.lge.hkmc.avn.appfunc.appInterface.NotifySystemPopupRequest \
		int32:250 "array:byte:$_p" >/dev/null 2>&1 || true
}

if [ "$POPUP_ONLY" = "1" ]; then
	show_popup
	exit 0
fi

STAGE="/tmp/addiocollect.$$"
_job_pids=""
trap 'rm -rf "$STAGE"' EXIT
# Stopped from outside (time limit, stick pulled): end here, do not go on without the staging files.
trap 'kill $_job_pids 2>/dev/null; rm -rf "$STAGE" 2>/dev/null; exit 130' INT
trap 'kill $_job_pids 2>/dev/null; rm -rf "$STAGE" 2>/dev/null; exit 143' TERM
mkdir -p "$STAGE/logs" || exit 1
REPORT_TMP="$USB/.addioCable-bugreport.tmp"; ARCHIVE_TMP="$USB/.addioCable-logs.tmp"
rm -f "$USB/LOGS-READY.txt" "$REPORT_TMP" "$ARCHIVE_TMP" 2>/dev/null

# The filter is the slow part and runs on one core per file: redact_bg starts it in the background
# and leaves a core to CarPlay. redact_wait must follow before anything reads the results.
_cpus=$(grep -c '^processor' /proc/cpuinfo 2>/dev/null)
case "$_cpus" in ''|*[!0-9]*) _cpus=2 ;; esac
_jobs_max=$((_cpus - 1)); [ "$_jobs_max" -ge 1 ] || _jobs_max=1; [ "$_jobs_max" -le 3 ] || _jobs_max=3
_jobs_max=${COLLECT_JOBS:-$_jobs_max}
_job_n=0
redact_bg() {
	[ -f "$1" ] || return 0
	redact_file "$@" &
	_job_pids="$_job_pids $!"; _job_n=$((_job_n + 1))
	if [ "$_job_n" -ge "$_jobs_max" ]; then	# POSIX sh has no `wait -n`: wait for the oldest
		set -- $_job_pids
		wait "$1"; shift
		_job_pids="$*"; _job_n=$((_job_n - 1))
	fi
}
redact_wait() {
	[ -z "$_job_pids" ] || wait $_job_pids
	_job_pids=""; _job_n=0
}

redact_file() {
	_src=$1; _dst=$2; _max=${3:-0}
	[ -f "$_src" ] || return 0
	if [ "$_max" -gt 0 ] 2>/dev/null && [ "$(wc -c < "$_src")" -gt "$_max" ]; then
		# Drop the first line: tail can cut off the label the filter needs.
		tail -c "$_max" "$_src" 2>/dev/null | sed 1d | redact_stream > "$_dst"
	else
		redact_stream < "$_src" > "$_dst"
	fi
}

# ---- 1. Build 01-summary.txt ---------------------------------------------------------------
{
	echo "=== addioCable Diagnostic Summary ==="
	echo "Timestamp: $(date 2>/dev/null || echo unknown)"
	echo "Uptime: $(cat /proc/uptime 2>/dev/null || echo unknown)"
	echo "Kernel: $(uname -a 2>/dev/null || echo unknown)"
	echo ""

	echo "== Installed addioCable Hashes =="
	for f in "$RW_OM/iap2/iap2bt" "$RW_OM/iap2/iap2vs" "$RW_OM/iap2/libcpaac.so" "$RW_OM/iap2/libhudshim.so" "$RW_OM/iap2/iap2_bridge.sh"; do
		if [ -f "$f" ]; then
			sha256sum "$f" 2>&1 || shasum -a 256 "$f" 2>&1 || ls -la "$f" 2>&1
		else
			echo "absent: $f"
		fi
	done
	echo ""

	echo "== Firmware & Platform =="
	[ -f "$ETC_DIR/version.txt" ] && { echo "-- $ETC_DIR/version.txt --"; cat "$ETC_DIR/version.txt" 2>/dev/null; }
	echo "-- Stock Bluetooth & Framework Hashes --"
	ls -la /tmp/vbtd "$APP_DIR/bin/vbtd"* 2>/dev/null || true
	for sf in "$APP_DIR/bin/vbtd-51" "$APP_DIR/bin/vbtd-63" "$APP_DIR/lib/libCarPlayAppFramework.so"; do
		[ -f "$sf" ] && { sha256sum "$sf" 2>&1 || shasum -a 256 "$sf" 2>&1; }
	done
	for vf in "$APP_DIR"/share/version/* "$APP_DIR"/share/version/MAINCONFIG.json; do
		[ -f "$vf" ] && { echo "-- $vf (head) --"; head -n 30 "$vf" 2>/dev/null; break; }
	done
	[ -f /proc/cmdline ] && { echo "-- /proc/cmdline --"; cat /proc/cmdline 2>/dev/null; }
	echo ""

	echo "== Jailbreak & Smack State =="
	ls -ld "$RW_OM"/../sinon* "$RW_OM"/../eris* /rw_data/sinon* /rw_data/eris* 2>/dev/null | head -n 20 || true
	[ -f "$ETC_DIR/smack_setup.sh" ] && { echo "-- smack_setup.sh bringup-switch --"; grep -n 'bringup-switch' "$ETC_DIR/smack_setup.sh" 2>/dev/null || true; }
	[ -f /sys/fs/smackfs/enforce ] && echo "smackfs/enforce: $(cat /sys/fs/smackfs/enforce 2>/dev/null)"
	[ -f /sys/fs/smackfs/bringup-switch ] && echo "smackfs/bringup-switch: $(cat /sys/fs/smackfs/bringup-switch 2>/dev/null)"
	if command -v chsmack >/dev/null 2>&1; then
		echo "-- chsmack --"
		chsmack "$RW_OM" "$RW_OM"/iap2/* "$RUN_DIR" "$RUN_DIR"/* 2>/dev/null | head -n 80 || true
	fi
	echo ""

	echo "== Wireless Mode & Config =="
	for cf in "$RW_OM/iap2/mode.conf" "$RUN_DIR/mode" "$RW_OM/iap2/extra.conf" "$RW_OM/iap2_extra.conf" \
	          "$RW_OM/iap2/corners.conf" "$RUN_DIR/cpaac.corners" \
	          "$RW_OM/iap2/dock.conf" "$RUN_DIR/cpaac.dock" "$RW_OM/iap2/rhd" "$RW_OM/iap2/vs_rhd" "$RUN_DIR/cpaac.rhd" "$RW_OM/iap2/vs_split" "$RUN_DIR/cpaac.split" "$RUN_DIR/cpaac.ids" \
	          "$RW_OM/iap2/vs_cmd" "$RW_OM/iap2/vs_seats" "$RW_OM/iap2/vs_kept" "$RUN_DIR/vs-cmd" "$RUN_DIR/vs-climate" \
	          "$RW_OM/iap2/boot.trial" "$RW_OM/iap2/hudshim.trial" "$RW_OM/iap2/phones.cache"; do
		if [ -f "$cf" ]; then
			echo "-- $cf --"
			cat "$cf" 2>/dev/null
		fi
	done
	echo "-- flags --"
	ls -la "$RW_OM/iap2/autostart" "$RW_OM/iap2/nohudshim" "$RW_OM/iap2/wiredboot" "$RW_OM/iap2/display.conf" "$RW_OM/iap2/display_stock" \
	       "$RW_OM/iap2/vs_listen" "$RW_OM/iap2/vs_classic" "$RW_OM/iap2/vs_apps" "$RW_OM/iap2/vs_ultra" \
	       "$RUN_DIR/cpaac.ultra" "$RUN_DIR/cpaac.apps" "$RUN_DIR/cpaac.vspi" /tmp/CANService 2>&1 || true
	echo ""

	echo "== Key Processes =="
	for pdir in /proc/[0-9]*; do
		[ -r "$pdir/comm" ] || continue
		_comm=$(cat "$pdir/comm" 2>/dev/null)
		_cmd=$(tr '\0' ' ' < "$pdir/cmdline" 2>/dev/null)
		case "$_comm $_cmd" in
			*AppProjection*|*iap2bt*|*iap2vs*|*vbtd*|*micommanager_userspace*|*CANService*|*AppNavi*|*AppHomeScreen*|*BluetoothHMI*|*ApplicationManager*|*wpa_supplicant*|*dhcpd*)
				_pid=${pdir#/proc/}
				_rss=$(awk '/^VmRSS:/{print $2 " " $3}' "$pdir/status" 2>/dev/null)
				_smk=$(tr -d '\0\n' < "$pdir/attr/current" 2>/dev/null)
				echo "PID=$_pid COMM=$_comm RSS=[${_rss:-?}] SMACK=[${_smk:-?}] CMD=$_cmd"
				case "$_comm" in
					AppProjection)
						echo "  -- AppProjection maps --"
						grep -E 'cpaac|CarPlay|AirPlay|AAP|linux-head-unit' "$pdir/maps" 2>/dev/null | head -n 30 || true
						;;
					micommanager_us*)
						echo "  -- micommanager_userspace maps --"
						grep -E 'libdlt|hudshim' "$pdir/maps" 2>/dev/null | head -n 20 || true
						;;
				esac
				;;
		esac
	done
	echo ""

	echo "== Android Auto & CarPlay Runtime =="
	ls -la "$RUN_DIR" /tmp/iAp2Socket* 2>&1 || true
	if [ -f "$RUN_DIR/aa.env" ]; then
		echo "-- $RUN_DIR/aa.env --"
		cat "$RUN_DIR/aa.env" 2>/dev/null
	fi
	if [ -f "$RUN_DIR/state" ]; then
		echo "-- $RUN_DIR/state (last 40 non-tap_event lines) --"
		grep -v 'tap_event' "$RUN_DIR/state" 2>/dev/null | tail -n 40
	fi
	echo "-- active TCP/UDP sockets (:5288=14A8, :7000=1B58, :7099=1BBB) --"
	if [ -r /proc/net/tcp ]; then
		grep -iE ':14A8|:1B58|:1BBB' /proc/net/tcp /proc/net/tcp6 /proc/net/udp /proc/net/udp6 2>/dev/null | head -n 30 || true
	fi
	echo "-- active UNIX sockets (iAp2, aa_, cp_) --"
	if [ -r /proc/net/unix ]; then
		grep -E 'iAp2|aa_|cp_' /proc/net/unix 2>/dev/null | head -n 30 || true
	fi
	echo ""

	echo "== Wi-Fi & RF =="
	if command -v wpa_cli >/dev/null 2>&1; then
		_wctrl=/var/run/wpa_supplicant
		[ -e "$_wctrl/wlan0" ] || { [ -d "$RUN_DIR/usb-wpa" ] && _wctrl="$RUN_DIR/usb-wpa"; }
		echo "-- wpa_cli status ($_wctrl) --"
		wpa_cli -p "$_wctrl" -i wlan0 status 2>&1 || true
	fi
	command -v iw >/dev/null 2>&1 && {
		echo "-- iw dev wlan0 info --"; iw dev wlan0 info 2>&1 || true
		echo "-- iw dev wlan0 station dump --"; iw dev wlan0 station dump 2>&1 || true
	}
	if command -v wl >/dev/null 2>&1; then
		echo "-- wl status/rate/chanspec/chanim_mode/bw_cap/vhtmode/mpc/PM/wme_apsd/scansuppress/ampdu_mpdu/ampdu_ba_wsize/ampdu_txaggr/ampdu_rxaggr/txbf/frameburst/chanim_stats/assoclist --"
		wl -i wlan0 status 2>&1 || true
		wl -i wlan0 rate 2>&1 || true
		wl -i wlan0 chanspec 2>&1 || true
		wl -i wlan0 chanim_mode 2>&1 || true
		wl -i wlan0 bw_cap 5g 2>&1 || true
		wl -i wlan0 vhtmode 2>&1 || true
		wl -i wlan0 mpc 2>&1 || true
		wl -i wlan0 PM 2>&1 || true
		wl -i wlan0 wme_apsd 2>&1 || true
		wl -i wlan0 scansuppress 2>&1 || true
		wl -i wlan0 ampdu_mpdu 2>&1 || true
		wl -i wlan0 ampdu_ba_wsize 2>&1 || true
		wl -i wlan0 ampdu_txaggr 2>&1 || true
		wl -i wlan0 ampdu_rxaggr 2>&1 || true
		wl -i wlan0 txbf 2>&1 || true
		wl -i wlan0 frameburst 2>&1 || true
		wl -i wlan0 chanim_stats 2>&1 | head -n 6 || true
		wl -i wlan0 assoclist 2>&1 || true
	elif [ -x "$RW_OM/iap2/iap2bt" ]; then
		echo "-- iap2bt wlcmd --"
		"$RW_OM/iap2/iap2bt" wlcmd status 2>&1 || true
		"$RW_OM/iap2/iap2bt" wlcmd chanspec 2>&1 || true
	fi
	command -v ip >/dev/null 2>&1 && { echo "-- ip addr wlan0 --"; ip addr show dev wlan0 2>&1 || true; }
	echo ""

	echo "== SocketCAN & EV SoC =="
	command -v ip >/dev/null 2>&1 && { ip -details link show can0 2>&1 || true; ip -details link show can1 2>&1 || true; }
	[ -f "$RW_OM/ev-soc" ] && { echo "-- ev-soc --"; cat "$RW_OM/ev-soc" 2>/dev/null; }
	[ -f "$RW_OM/ev-soh" ] && { echo "-- ev-soh --"; cat "$RW_OM/ev-soh" 2>/dev/null; }
	for _vsb in "$USB/iap2/iap2vs" "$RW_OM/b/iap2vs" "$RW_OM/iap2/iap2vs"; do
		[ -f "$_vsb" ] || continue
		_vs_run="$_vsb"
		case "$_vsb" in
			"$USB"/*)
				cp -f "$_vsb" /tmp/.addio-vsprobe.$$ 2>/dev/null && chmod 755 /tmp/.addio-vsprobe.$$ 2>/dev/null && _vs_run="/tmp/.addio-vsprobe.$$" || continue
				;;
			*)
				[ -x "$_vsb" ] || continue
				;;
		esac
		_probe_out=$("$_vs_run" can-probe 1400 2>/dev/null)
		_probe_rc=$?
		case "$_vs_run" in /tmp/.addio-vsprobe.*) rm -f "$_vs_run" 2>/dev/null || true ;; esac
		if [ "$_probe_rc" -eq 0 ] && [ -n "$_probe_out" ]; then
			echo "-- Climate CAN family probe (read-only) --"
			printf '%s\n' "$_probe_out"
			break
		fi
	done
	echo ""

	echo "== VBTConfig.json =="
	[ -f "$APP_DIR/data/vbt/VBTConfig.json" ] && cat "$APP_DIR/data/vbt/VBTConfig.json" 2>/dev/null || echo "absent"
	echo ""

	echo "== Systemd Services =="
	if command -v systemctl >/dev/null 2>&1; then
		for svc in om-iap2-boot.service om-hudshim-early.service vbtd.service; do
			echo "-- $svc --"
			systemctl is-enabled "$svc" 2>&1 || true
			systemctl is-active "$svc" 2>&1 || true
			systemctl status --no-pager -n 10 "$svc" 2>&1 || true
		done
		echo "-- failed units --"
		systemctl --failed --no-legend 2>&1 | head -n 20 || true
	else
		echo "systemctl unavailable"
	fi
} | redact_stream > "$STAGE/01-summary.txt"

# ---- 2. Copy & redact individual logs into staging logs/ -----------------------------------
for f in INSTALL.log CONTROL.log SINON.log ERIS.log; do
	redact_bg "$USB/$f" "$STAGE/logs/$f" 204800
done

redact_bg "$RW_OM/iap2-bridge-boot.log" "$STAGE/logs/iap2-bridge-boot.log" 262144
redact_bg "$RW_OM/iap2-usb-watch.log" "$STAGE/logs/iap2-usb-watch.log" 65536
redact_bg "$RW_OM/iap2bt.log" "$STAGE/logs/iap2bt.log" 524288
redact_bg "$RW_OM/iap2-hudshim.log" "$STAGE/logs/iap2-hudshim.log" 262144
redact_bg "$RW_OM/iap2-ap.log" "$STAGE/logs/iap2-ap.log" 262144
redact_bg "$RW_OM/iap2-wpa5.log" "$STAGE/logs/iap2-wpa5.log" 262144
redact_bg "$RW_OM/iap2-dhcp.log" "$STAGE/logs/iap2-dhcp.log" 262144
redact_bg "$RW_OM/iap2-on.out" "$STAGE/logs/iap2-on.out" 131072
redact_bg "$RW_OM/flight-recorder.log" "$STAGE/logs/flight-recorder.log" 262144
redact_bg "/tmp/flight_watch/telemetry.tsv" "$STAGE/logs/flight-telemetry.tsv" 65536
redact_bg "/tmp/flight_watch/cpu-top.log" "$STAGE/logs/flight-cpu-top.log" 65536
redact_bg "/tmp/flight_watch/dbus-events.log" "$STAGE/logs/flight-dbus-events.log" 65536
# The last three boots (rotate_boot_history) - a collect stick on a single-port car replaces the
# adapter, so the boot worth reading is usually an earlier one - and the saved AP and bridge
# config those boots reuse, with the passphrase blanked.
for _h in 1 2 3; do
	for _hf in "$RW_OM/history/prev-$_h"/*; do
		[ -f "$_hf" ] && redact_bg "$_hf" "$STAGE/logs/prev-$_h-${_hf##*/}" 262144
	done
	# What the flight recorder saved of the drive before that boot (shim log, telemetry, CPU): these live in
	# RAM, so this is the only copy. Files that are in prev-N as well are left out.
	for _hf in "$RW_OM/history/prev-$_h/last-session"/*; do
		[ -f "$_hf" ] && [ ! -f "$RW_OM/history/prev-$_h/${_hf##*/}" ] &&
			redact_bg "$_hf" "$STAGE/logs/prev-$_h-session-${_hf##*/}" 131072
	done
done
for _cf in "$RW_OM/iap2/boot-ap.conf" "$RW_OM/iap2/boot.conf"; do
	[ -f "$_cf" ] || continue
	sed -e 's/^\([[:space:]]*psk=\).*/\1<redacted>/' -e 's/^\(passphrase=\).*/\1<redacted>/' "$_cf" |
		redact_stream > "$STAGE/logs/saved-${_cf##*/}.txt"
done

redact_bg "$RUN_DIR/cpaac.log" "$STAGE/logs/cpaac-run.log" 393216
redact_bg "$RUN_DIR/cpaac-prev.log" "$STAGE/logs/cpaac-prev.log" 262144
redact_bg "$RUN_DIR/cpaac-ultra.log" "$STAGE/logs/cpaac-ultra.log" 262144
redact_bg "$RUN_DIR/iap2vs.log" "$STAGE/logs/iap2vs.log" 262144
redact_bg "$RUN_DIR/hud-shim.log" "$STAGE/logs/hud-shim.log" 262144
for _btf in aprojection_backtrace.txt AppManager_deregister.txt AppManager_backtrace.txt; do
	if [ -f "$LOG_DATA/backtrace/$_btf" ]; then
		tail -c 65536 "$LOG_DATA/backtrace/$_btf" 2>/dev/null | tr -cd '\11\12\15\40-\176' | redact_stream > "$STAGE/logs/$_btf"
	fi
done
if [ -f "$RUN_DIR/iap2-chanmon.log" ]; then
	redact_bg "$RUN_DIR/iap2-chanmon.log" "$STAGE/logs/iap2-chanmon.log" 262144
elif [ -f "$RW_OM/iap2-chanmon.log" ]; then
	redact_bg "$RW_OM/iap2-chanmon.log" "$STAGE/logs/iap2-chanmon.log" 262144
fi

redact_wait

# ---- 3. Decoded DLT extracts (newest 2 .dlt files if dlt-convert exists) -------------------
if command -v dlt-convert >/dev/null 2>&1; then
	_dlt_files=""
	for _dd in "$LOG_DATA/dltlog" "$LOG_DATA/standarddlt"; do
		[ -d "$_dd" ] || continue
		_found=$(ls -t "$_dd"/*.dlt 2>/dev/null | head -n 2)
		if [ -n "$_found" ]; then
			_dlt_files="$_found"
			break
		fi
	done
	if [ -n "$_dlt_files" ]; then
		# Decoded once and read by both filters: decoding is slow, and the text is too big to keep in RAM.
		dlt_text() {
			for _df in $_dlt_files; do
				echo "--- DLT: $_df ---"
				dlt-convert -a "$_df" 2>/dev/null
			done
		}
		dlt_projection() {
			grep -aE ' PRJA | PRJP | AAP | APPR | IAP2 | VBT | BTUI | APPM | WIFM | CONN |AppProjection|CarPlay|AirPlay|AndroidAuto|CAAPCtrl|CCarPlayCtrl|PeriodicPing|TcpTransport|TcpServer|iAP2|vbtd|wlan0|wpa_supplicant|SigNum|segfault|backtrace' \
		  | grep -avE 'BluetoothAppEngine|BluetoothMedia::GetDefaultPlayer|getNowPlayingIndex|GetExistNowPlayingList|slotControlPlaybackFromASW|handleSatellitesDataFromLM' \
		  | tail -n 500 | redact_stream > "$STAGE/logs/dlt-projection-bt-wifi.txt"
		}
		dlt_cluster() {
			grep -aE 'MMUS.*WRITE Data|04 cc|04 e8|06 3e|06 e7|01 15|01 23|01 e7|04 9b|sendTurnData|sendCluster|PE02|AppNavi|NaviInfo|TurnByTurn' \
		  | tail -n 300 | redact_stream > "$STAGE/logs/dlt-cluster-tbt-can.txt"
		}
		if mkfifo "$STAGE/dlt.fifo" 2>/dev/null || mknod "$STAGE/dlt.fifo" p 2>/dev/null; then
			dlt_cluster < "$STAGE/dlt.fifo" &
			_dlt_pid=$!
			dlt_text | tee "$STAGE/dlt.fifo" | dlt_projection
			wait "$_dlt_pid"
			rm -f "$STAGE/dlt.fifo"
		else
			dlt_text | dlt_projection
			dlt_text | dlt_cluster
		fi
	fi
fi

# ---- 4. Kernel & crash summary -------------------------------------------------------------
{
	echo "== Backtraces & Ramoops =="
	ls -lt "$LOG_DATA/backtrace" 2>/dev/null | head -n 20 || echo "no $LOG_DATA/backtrace"
	ls -lt "$LOG_DATA/ramoops" 2>/dev/null | head -n 20 || echo "no $LOG_DATA/ramoops"
	for _bt in $(ls -t "$LOG_DATA/backtrace"/*backtrace* 2>/dev/null | head -n 6); do
		[ -f "$_bt" ] || continue
		echo "-- backtrace ($_bt, last 16 KB) --"
		tail -c 16384 "$_bt" 2>/dev/null | tr -cd '\11\12\15\40-\176'
		echo ""
	done
	for _am in "$LOG_DATA/backtrace/AppManager_deregister.txt" "$LOG_DATA/backtrace/AppManager_info.txt"; do
		[ -f "$_am" ] || continue
		echo "-- AppManager ($_am, last 8 KB) --"
		tail -c 8192 "$_am" 2>/dev/null | tr -cd '\11\12\15\40-\176'
		echo ""
	done
	echo "== dmesg (last 300 lines) =="
	dmesg 2>/dev/null | tail -n 300 || echo "dmesg unavailable"
} | redact_stream > "$STAGE/logs/kernel-and-crashes.txt"

# ---- 5. Assemble single-file addioCable-bugreport.txt (~100-400 KB, capped < 512 KB) -------
append_section() {
	_title=$1; _file=$2; _maxbytes=$3
	[ -s "$_file" ] || return 0
	echo ""
	echo "===== $_title ====="
	( tail -c "$_maxbytes" "$_file" 2>/dev/null || cat "$_file" 2>/dev/null )
	echo ""
}

{
	cat <<'EOF'
================================================================================
  addioCable Diagnostic Bug Report (Privacy-Redacted)
================================================================================
Wi-Fi passwords/PSKs, VINs, phone numbers, and unique device MAC addresses have
been automatically redacted from this report.

Attach THIS file (addioCable-bugreport.txt) directly to your GitHub Issue at:
  https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose
================================================================================

EOF
	cat "$STAGE/01-summary.txt"
	append_section "INSTALL.log" "$STAGE/logs/INSTALL.log" 24576
	append_section "CONTROL.log" "$STAGE/logs/CONTROL.log" 24576
	append_section "iap2-bridge-boot.log" "$STAGE/logs/iap2-bridge-boot.log" 40960
	append_section "iap2-usb-watch.log" "$STAGE/logs/iap2-usb-watch.log" 16384
	append_section "iap2bt.log (tail)" "$STAGE/logs/iap2bt.log" 81920
	append_section "cpaac-prev.log (pre-restart tail)" "$STAGE/logs/cpaac-prev.log" 32768
	append_section "cpaac-run.log (tail)" "$STAGE/logs/cpaac-run.log" 65536
	append_section "cpaac-ultra.log (tail)" "$STAGE/logs/cpaac-ultra.log" 16384
	append_section "iap2vs.log (CarPlay Ultra)" "$STAGE/logs/iap2vs.log" 40960
	append_section "hud-shim.log" "$STAGE/logs/hud-shim.log" 32768
	for _af in iap2-ap.log iap2-wpa5.log iap2-dhcp.log; do
		append_section "$_af" "$STAGE/logs/$_af" 24576
	done
	append_section "flight-recorder.log" "$STAGE/logs/flight-recorder.log" 32768
	append_section "flight-telemetry.tsv (tail)" "$STAGE/logs/flight-telemetry.tsv" 16384
	append_section "flight-cpu-top.log (tail)" "$STAGE/logs/flight-cpu-top.log" 16384
	append_section "dlt-projection-bt-wifi.txt" "$STAGE/logs/dlt-projection-bt-wifi.txt" 49152
	append_section "dlt-cluster-tbt-can.txt" "$STAGE/logs/dlt-cluster-tbt-can.txt" 32768
	append_section "kernel-and-crashes.txt" "$STAGE/logs/kernel-and-crashes.txt" 40960
	echo "===== end of report ====="
} > "$REPORT_TMP"

# ---- 6. Build addioCable-logs.tar.gz -------------------------------------------------------
# Both get their real name only once complete. Without them (stick full or pulled out) there is no "ready"
# note and no popup that says so; a report from before stays.
if ! tar -czf "$ARCHIVE_TMP" -C "$STAGE" . 2>/dev/null ||
	! tail -n 1 "$REPORT_TMP" 2>/dev/null | grep -q '^===== end of report =====$' ||
	! mv -f "$REPORT_TMP" "$USB/addioCable-bugreport.txt" ||
	! mv -f "$ARCHIVE_TMP" "$USB/addioCable-logs.tar.gz"; then
	rm -f "$REPORT_TMP" "$ARCHIVE_TMP" 2>/dev/null
	echo "collect: could not write the report to $USB (stick full or removed?)" >&2
	exit 1
fi

# ---- 7. Populate USB/collected/ and USB/diag/system.txt with REDACTED copies ---------------
if [ -d "$USB/collected" ]; then
	rm -rf "$USB/collected-prev"
	mv "$USB/collected" "$USB/collected-prev" 2>/dev/null || true
fi
mkdir -p "$USB/collected" "$USB/diag"
for _lf in "$STAGE"/logs/*; do
	[ -f "$_lf" ] && cp "$_lf" "$USB/collected/$(basename "$_lf")" 2>/dev/null || true
done
# Only copy pcap if user explicitly armed collect-pcap
if [ -f "$USB/collect-pcap" ] && [ -f "$RW_OM/iap2-udp.pcap" ]; then
	cp "$RW_OM/iap2-udp.pcap" "$USB/collected/iap2-udp.pcap" 2>/dev/null || true
fi
# Vehicle state (vs-on): what the phone sent (decode with scripts/vs-decode.py), and the
# shim's lines about it from the whole cpaac.log (cpaac-run.log above only has its tail). The .bin files
# are raw, so they stay out of the shareable report and archive.
for _vf in "$RUN_DIR/vs-0.bin" "$RUN_DIR/vs-1.bin" "$RUN_DIR/vs-2.bin"; do
	[ -f "$_vf" ] && cp "$_vf" "$USB/collected/${_vf##*/}" 2>/dev/null || true
done
if [ -f "$RW_OM/iap2/vs_listen" ] && [ -f "$RUN_DIR/cpaac.log" ]; then
	grep -a -A 1 -E 'vehicle state|dock:|enabledFeatures|SETUP |/info reply|data stream|pairing:|cpaac loaded|teardown' "$RUN_DIR/cpaac.log" 2>/dev/null \
		| head -n 1500 | redact_stream > "$USB/collected/vehicle-state.log"
fi
# iap2vs: what the phone asked for and set, and the fixed answers
[ -f "$RUN_DIR/iap2vs.log" ] && head -n 5000 "$RUN_DIR/iap2vs.log" 2>/dev/null | redact_stream > "$USB/collected/iap2vs.log"
cp "$STAGE/01-summary.txt" "$USB/diag/system.txt" 2>/dev/null || true

# Flush every large report, archive, collected file, and directory entry to USB NAND via fsync(2)
# BEFORE creating LOGS-READY.txt so unplugging on exFAT never leaves ValidDataLength=0 (zero-filled files).
usb_fsync "$USB/addioCable-bugreport.txt" "$USB/addioCable-logs.tar.gz" "$USB/diag/system.txt" "$USB/collected"/* "$USB/collected" "$USB/diag" "$USB"

# ---- 8. Write LOGS-READY.txt LAST after fsync ----------------------------------------------
_fw=$(head -n 1 "$ETC_DIR/version.txt" 2>/dev/null | tr -d '\r\n')
[ -n "$_fw" ] || _fw="unknown"
_mode=$(cat "$RUN_DIR/mode" 2>/dev/null || sed -n 's/^mode=//p' "$RW_OM/iap2/mode.conf" 2>/dev/null | head -n 1)
[ -n "$_mode" ] || _mode="unknown"

cat > "$USB/LOGS-READY.txt" <<EOF
addioCable Diagnostic Logs Ready!
=================================
Timestamp: $(date 2>/dev/null || echo unknown)
Firmware:  $_fw
Mode:      $_mode

All Wi-Fi passwords, VINs, phone numbers, and unique device MACs have been
automatically redacted.

HOW TO SHARE YOUR LOGS:
  Drag and drop 'addioCable-bugreport.txt' (or 'addioCable-logs.tar.gz') into
  your GitHub Issue:
    https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose

You can safely unplug this USB stick from your car now.
EOF

usb_fsync "$USB/LOGS-READY.txt" "$USB"

# ---- 9. Best-effort native head-unit popup (unless deferred to payload.sh after marker mv) --
if [ "${COLLECT_DEFER_POPUP:-0}" != "1" ]; then
	show_popup
fi

exit 0
