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
	# BusyBox awk compiles a pattern that is built from strings again for every line, and that was nearly all the time a
	# report took. A pattern between slashes is compiled once. So each line marked "gate" asks with such a pattern
	# whether the slow ones can match at all. A new rule below needs its word here: tests/redact-gate.sh compares.
	function plain(s) {
		if (s ~ /[Pp][Aa][Ss][Ss]|[Pp][Ss][Kk]|vendor_elements|_ie[[:space:]]|ssh-|[Ss][Ss][Ii][Dd]|chars |uuid|identifier|Serial|ATD|\+C|len=|len:|ch=|hexdump|bplist|MMUS|wifi_connect/) return 0
		if (s ~ /[Rr]oad|[Ss]treet|toward|[Dd]est|[Mm]aneuver|[Dd]esc|instruction|Some\(/) return 0
		if (s ~ /[0-9A-Fa-f][0-9A-Fa-f][-:_ ][0-9A-Fa-f][0-9A-Fa-f][-:_ ][0-9A-Fa-f][0-9A-Fa-f][-:_ ][0-9A-Fa-f][0-9A-Fa-f][-:_ ][0-9A-Fa-f][0-9A-Fa-f][-:_ ][0-9A-Fa-f][0-9A-Fa-f]/) return 0
		if (s ~ /[Mm][Aa][Cc]|evice|ID: |for peer |[Bb][Dd]_?[Aa][Dd]|:[Ff][Ee][0-9A-Fa-f][0-9A-Fa-f]:|000080FE/) return 0
		if (s ~ /[0-9][[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,/) return 0
		if (s ~ /[A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9]/) return 0
		return 1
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
		if (str !~ /[0-9][[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,[[:space:]]*[0-9]+[[:space:]]*,/) return str	# gate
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
		if (str !~ /[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]/) return str	# gate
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
	function mask_joined_macs(str) {
		if (str !~ /[0-9A-Fa-f][0-9A-Fa-f][-:_][0-9A-Fa-f][0-9A-Fa-f][-:_][0-9A-Fa-f][0-9A-Fa-f][-:_][0-9A-Fa-f][0-9A-Fa-f][-:_][0-9A-Fa-f][0-9A-Fa-f][-:_][0-9A-Fa-f][0-9A-Fa-f]/) return str	# gate
		str = mask_sep_macs(str, mac_re, ":")
		str = mask_sep_macs(str, mac_us_re, "_")
		return mask_sep_macs(str, mac_hy_re, "-")
	}
	function mask_vin(str) {
		if (str !~ /[A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9][A-Z0-9]/) return str	# gate
		gsub(vin_re, "<VIN-REDACTED>", str)
		return str
	}
	# The Wi-Fi driver writes each byte as a signed number: "for peer ffffffde:ffffff9d:3:2f:62:4d"
	function mask_peer(str,    m, b) {
		if (!match(str, /for peer [0-9A-Fa-f]+:[0-9A-Fa-f]+:[0-9A-Fa-f]+:[0-9A-Fa-f]+:[0-9A-Fa-f]+:[0-9A-Fa-f]+/)) return str
		m = substr(str, RSTART + 9, RLENGTH - 9)
		if (m ~ /^[Ff:]+$/) return str
		split(m, b, ":")
		return substr(str, 1, RSTART + 8) b[1] ":" b[2] ":" b[3] ":xx:xx:" b[6] substr(str, RSTART + RLENGTH)
	}
	function mask_macs(str) {
		str = mask_peer(str)
		str = mask_eui64(str)
		str = mask_joined_macs(str)
		if (str ~ /(P2P|Beacon|Probe|Action|EAPOL)/ && str ~ /hexdump\(len=[0-9]+\):/) {
			sub(/hexdump\(len=[0-9]+\):.*$/, "hexdump: <FRAME-HEX-REDACTED>", str)
		}
		if (str ~ /(P2P|hexdump|peer|BSSID|addr)/) {
			str = mask_sep_macs(str, mac_sp_re, " ")
		}
		str = mask_hex12_macs(str)
		str = mask_dec_macs(str)
		gsub(/(wps_uuid|uuid)[[:space:]]*=[[:space:]]*[0-9A-Fa-f-]+/, "uuid=<UUID-REDACTED>", str)
		# iPhoneInfo of iap2bt: the USB identifier of the iPhone is its UDID
		gsub(/usb_transport_identifier[[:space:]]*[:=][[:space:]]*(Some\()?"?[0-9A-Fa-f-]+"?\)?/, "usb_transport_identifier: <UDID-REDACTED>", str)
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
		if (str !~ /[Rr]oad|[Ss]treet|toward|[Dd]est|[Mm]aneuver|[Dd]esc|instruction|Some\(|MMUS/) return str	# gate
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
		if (plain(line)) { print line; next }	# gate
		gsub(/wpa_passphrase[[:space:]]*=[[:space:]]*"[^"]*"/, "wpa_passphrase=\"<PSK-REDACTED>\"", line)
		gsub(/wpa_passphrase[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "wpa_passphrase=<PSK-REDACTED>", line)
		gsub(/passphrase[[:space:]]*=[[:space:]]*"[^"]*"/, "passphrase=\"<PSK-REDACTED>\"", line)
		gsub(/passphrase[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "passphrase=<PSK-REDACTED>", line)
		gsub(/passphrase[[:space:]]*:[[:space:]]*"[^"]*"/, "passphrase: \"<PSK-REDACTED>\"", line)
		gsub(/psk[[:space:]]*=[[:space:]]*"[^"]*"/, "psk=\"<PSK-REDACTED>\"", line)
		gsub(/psk[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "psk=<PSK-REDACTED>", line)
		gsub(/PSK[[:space:]]*=[[:space:]]*"[^"]*"/, "PSK=\"<PSK-REDACTED>\"", line)
		gsub(/PSK[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "PSK=<PSK-REDACTED>", line)
		gsub(/password[[:space:]]*=[[:space:]]*"[^"]*"/, "password=\"<PSK-REDACTED>\"", line)
		gsub(/password[[:space:]]*=[[:space:]]*[^[:space:];,"]+/, "password=<PSK-REDACTED>", line)
		gsub(/ssh-(rsa|ed25519|dss|ecdsa)[[:space:]]+[A-Za-z0-9+\/=]+/, "ssh-key <SSH-KEY-REDACTED>", line)
		# wpa_cli, iw and wl status lines
		sub(/^ssid=.*/, "ssid=<SSID-REDACTED>", line)
		sub(/^[[:space:]]+ssid .*/, "ssid <SSID-REDACTED>", line)
		sub(/^SSID: .*/, "SSID: <SSID-REDACTED>", line)
		gsub(/ap_vendor_elements[[:space:]]*=[[:space:]]*"?[0-9A-Fa-f]+"?/, "ap_vendor_elements=<CARPLAY-IE-REDACTED>", line)
		gsub(/(add_ie|del_ie)[[:space:]]+[0-9]+[[:space:]]+([0-9]+[[:space:]]+)?00:?[Aa]0:?40[[:space:]]+([0-9]+[[:space:]]+)?[0-9A-Fa-f]+/, "add_ie <CARPLAY-IE-REDACTED>", line)
		gsub(/ chars \047.*\.\.\.\047 from /, " chars from ", line)
		line = mask_hex_dump(line)
		line = mask_macs(line)
		line = mask_nav(line)
		line = mask_vin(line)
		gsub(/ATD[0-9+*#]+/, "ATD<PHONE-REDACTED>", line)
		gsub(/\+CLIP:[[:space:]]*"[^"]*"/, "+CLIP: \"<PHONE-REDACTED>\"", line)
		# the other answers of the phone with a number: call list, second call, own number (it may come after a name)
		while (match(line, /\+(CLCC|CCWA|CNUM|COLP):[^"<]*"[-+*# ()0-9]+"/) || match(line, /\+CNUM:[^<]*"[-+*# ()0-9]+"/)) {
			_ph = substr(line, RSTART, RLENGTH); sub(/"[-+*# ()0-9]+"$/, "\"<PHONE-REDACTED>\"", _ph)
			line = substr(line, 1, RSTART - 1) _ph substr(line, RSTART + RLENGTH)
		}
		print line
	}
	'
}

# The installed release, from the boot script that make_bundle.sh wrote it into
addio_version() {
	_v=$(sed -n 's/^ADDIO_VERSION=\([A-Za-z0-9._-]*\).*/\1/p' "$RW_OM/iap2/iap2_bridge.sh" 2>/dev/null | head -n 1)
	if [ -n "$_v" ]; then echo "$_v"
	elif [ -f "$RW_OM/iap2/iap2_bridge.sh" ]; then echo "not recorded (older than this file)"
	else echo "not installed"; fi
}

# ---- Overview: problems found, start times and drives of each boot in the logs ----------------
# One awk reads the logs and prints only numbers, dates, fixed words and names of crashed programs. The boot
# log has the clock and the uptime on each line; iap2bt.log counts from the start of iap2bt, which the boot
# log has with the pid; cpaac.log is in uptime. So a clock that jumps cannot change the numbers.
# NB: never use `awk -v`: Gen5W_L glibc-2.25 /bin/busybox awk 1.23.2 aborts with `free(): invalid pointer`.
FLIGHT_DIR="${COLLECT_FLIGHT_DIR:-/tmp/flight_watch}"
start_times() {
	LC_ALL=C ST_LD="$LOG_DATA" ST_IQ="${COLLECT_IQ_DIR:-/rw_data/ioniqapp}" ST_FW="$FLIGHT_DIR" ST_OM="$RW_OM" ST_RUN="$RUN_DIR" ST_NOW="$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null)" awk '
	function first(b, k, t) { if (!((b, k) in M) || t < M[b, k]) M[b, k] = t }
	function session(b, t, kind) {
		if (!((b, "session") in M) || t < M[b, "session"]) { M[b, "session"] = t; K[b] = kind }
		S[b, ++SN[b]] = t
	}
	# CarPlay / Android Auto sessions from start to end, for the whole drive
	function opened(b, t, kind) { if (b in OP) closed(b, t); OP[b] = t; OK[b] = kind }
	function closed(b, t) {
		if (!(b in OP)) return
		DS[b, ++DN[b]] = OP[b]; DE[b, DN[b]] = t; DK[b] = OK[b]
		delete OP[b]
	}
	function isfile(f,    l, r) { r = (getline l < f) >= 0; close(f); return r }	# also an empty file
	function stamp(l) { return l ~ /^\[ *[0-9]+\.[0-9]+\] / ? substr(l, 2, index(l, "] ") - 2) + 0 : -1 }
	function reach(b, t) { if (t > LT[b]) LT[b] = t }
	function span(t) { return t < 100 ? sprintf("%.1f s", t) : sprintf("%.0f min", t / 60) }
	function problem(when, text) { print "- " when "  " text; np++ }
	function crash(when, l,    name, note, k) {	# "[ 7606.805426] mediamanager[4048]: segfault at 0 ip ..."
		if (l ~ /^\[ *[0-9]+\.[0-9]+\] [A-Za-z0-9_.:-]+\[[0-9]+\]: segfault /) {
			name = substr(l, index(l, "] ") + 2); sub(/\[.*/, "", name); note = name == "mediamanager" ? ", a stock program for USB music, not part of CarPlay" : ""; name = name " crashed"
		} else if (l ~ /^\[ *[0-9]+\.[0-9]+\] Out of memory/) name = "a program was killed, the unit was out of memory"
		else return
		k = stamp(l) name	# the kernel log and the flight recorder have the same line
		if (k in CS) return
		CS[k] = 1; CW[++cn] = when; CT[cn] = name sprintf(" (%.0f s after power-on)", stamp(l)) note
	}
	# ApplicationManager notes each app that ended: "... a_nSigNum[15] a_strName[AppNavi] ... time (2026-12-27)13:57:02.141"
	# The power-on that a line of ApplicationManager with "(2026-12-27)13:57:02" belongs to; its age goes to AGE.
	function boot_at(l,    d, t, o, b, s, best) {
		match(l, /\(20[0-9-]+\)/); d = substr(l, RSTART + 1, 10); t = secs(substr(l, RSTART + 12, 8))
		best = -1; b = ""
		for (o = 1; o <= on && o <= 10; o++) {	# the last power-on before it, on the same day
			if (!(o in HD)) HD[o] = heading(ORDER[o])
			s = wrap(t - CK[ORDER[o]])
			if (index(HD[o], " " d " ") && t >= s && s <= LT[ORDER[o]] + 60 && (best < 0 || s < best)) { best = s; b = ORDER[o] }
		}
		AGE = best
		return b
	}
	# CarPlay (110) was wanted in front, but had no picture after 10 s: "rollbackTransition [1][11][110] ... (2026-12-27)19:18:27.994"
	function rolled(l,    b, k) {
		if (l !~ /rollbackTransition \[1\]\[[0-9]+\]\[11[01]\].*\(20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]\)[0-9][0-9]:[0-9][0-9]:[0-9][0-9]/) return
		b = boot_at(l)
		if (AGE < 0) return
		if (!RB[b]++ || AGE < RF[b]) RF[b] = AGE
		if (AGE > RL[b]) RL[b] = AGE
		# the same request given up again and again is one line
		if ((k = GI[b]) && GR[b] == QR[b]) { GN2[b, k]++; GE[b, k] = AGE }
		else { event(b, AGE, "no picture within 10 s, the car gave up"); GI[b] = EC[b]; GR[b] = QR[b] }
		GT2[b] = AGE
	}
	# What happened with the screen, in order: from ApplicationManager, the shim and the taps that IONIQ Tools notes.
	function event(b, t, x) { EV[b, ++EC[b]] = t; EX[b, EC[b]] = x }
	# "requestShow AppId[APP_CARPLAY][110] reason[316] display[1] ... (2026-12-27)19:18:18.062"
	function wanted(l,    b, app, id, r) {
		if (l !~ /requestShow AppId\[[A-Z0-9_]+\]\[[0-9]+\] reason\[[0-9]+\] display\[1\].*\(20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]\)[0-9][0-9]:[0-9][0-9]:[0-9][0-9]/) return
		b = boot_at(l)
		if (AGE < 0) return
		app = l; sub(/^.*AppId\[/, "", app); id = app; sub(/\].*/, "", app); sub(/^[^[]*\[/, "", id); id += 0
		r = l; sub(/^.*reason\[/, "", r); r += 0
		QR[b] = id "/" r
		if (GI[b] && GR[b] == QR[b] && AGE - GT2[b] < 2) return	# asked again right after giving up
		GI[b] = 0
		event(b, AGE, "the car wants " (id == 110 ? "CarPlay" : id == 111 ? "Android Auto" : id == 11 ? "Home" : app) " in front, reason " r "" (r == 41 || r == 42 ? " (as from its tile)" : r == 316 ? " (star button)" : ""))
	}
	function tapped(l,    b) {	# "(2026-12-27)19:18:30 tap 9"
		if (l !~ /^\(20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]\)[0-9][0-9]:[0-9][0-9]:[0-9][0-9] tap [89]$/) return
		b = boot_at(l)
		if (AGE >= 0) event(b, AGE, "tap on the " (l ~ /8$/ ? "Android Auto" : "CarPlay") " tile, but Home stayed")
	}
	function screen_line(b, t, m, l) {
		if (m ~ /^screen: now with the (phone|car|nobody)$/) event(b, t, "the screen is now with the " substr(m, 22))
		else if (m ~ /^screen: the car (takes|gives up|borrows|gives back) the screen/) { sub(/ \(.*/, "", m); event(b, t, substr(m, 9)) }
		else if (m ~ /^screen: the car asks the phone for its picture/) event(b, t, "the car asks the phone for its picture")
		else if (m ~ /^screen: the session ended while/) event(b, t, "the session ended while CarPlay was in front")
		else if (m ~ /^screen watch: the car has waited/) event(b, t, "addioCable asks the phone for its picture" (index(l, "AppProjection did not ask") ? ", because the car did not" : ", because no answer came"))
		else if (m ~ /^picture: first video/) event(b, t, "first video from the phone")
	}
	function events_of(b,    i, j, k, n, line) {
		n = EC[b]
		for (i = 1; i <= n; i++) {	# in order of time; events of one source are in order already
			for (j = i - 1; j >= 1 && EV[b, SO[j]] > EV[b, i]; j--) SO[j + 1] = SO[j]
			SO[j + 1] = i
		}
		for (i = 1; i <= n; i++) {	# the first 20 and the last 40
			if (n > 60 && i > 20 && i <= n - 40) {
				if (i == 21) print "          ... " n - 60 " more, see AppManager_info.txt and cpaac-run.log in the archive"
				continue
			}
			k = SO[i]; line = sprintf("%8.1f  ", EV[b, k]) EX[b, k]
			if (GN2[b, k]) line = line sprintf(", asked again and gave up %d more times until %.0f s", GN2[b, k], GE[b, k])
			print line
		}
	}
	function ended(l,    b, best, name, sig, k) {
		if (l !~ /a_nSigNum\[[0-9]+\] a_strName\[[A-Za-z0-9_]+\].*\(20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]\)[0-9][0-9]:[0-9][0-9]:[0-9][0-9]/) return
		b = boot_at(l); best = AGE
		if (best < 0) return
		name = l; sub(/^.*a_strName\[/, "", name); sub(/\].*/, "", name)
		sig = l; sub(/^.*a_nSigNum\[/, "", sig); sig += 0; k = b SUBSEP name SUBSEP sig
		if (!(k in EN)) { EK[++en] = k; ES[k] = best }
		EN[k]++; if (best < ES[k]) ES[k] = best
	}
	function ended_of(b,    i, a, n, t) {
		for (i = 1; i <= en; i++) {
			split(EK[i], a, SUBSEP); n = EN[EK[i]]
			if (a[1] != b) continue
			t = a[3] == 15 ? " was stopped by the system" : " crashed (signal " a[3] ")"
			if (n > 1) t = t " " n " times, first"
			t = t sprintf(" %.0f s after power-on", ES[EK[i]])
			if (a[3] == 15 && ES[EK[i]] < 180) t = t ", as it does with an app that takes over 10 s to start"
			if (a[2] == "AppProjection") t = t ": CarPlay and Android Auto end with it"
			problem(substr(heading(b), 6), a[2] t)
		}
	}
	# The flight recorder copies the "audio glitch" lines of the shim, then a CPU line. One gap can have
	# several of them: its start (now - age of the newest packet) stays the same.
	function gap(l,    t, age, st, k) {
		t = stamp(l); age = l; sub(/^.*, newest packet /, "", age); age = age / 1000
		if (age < 3 || age > 600) return
		st = t - age; k = GN[rn] + 0
		if (!k || st > GS[rn, k] + 1 || st < GS[rn, k] - 1) { k = ++GN[rn]; GS[rn, k] = st }
		GA[rn, k] = age; GT[rn, k] = t; GW[rn, k] = nw; GC[rn, k] = ""; gn = 2
	}
	function recorder(l,    a, i) {
		if (l ~ /^\[20[0-9-]+ [0-9:]+ \| up [0-9.]+s\]/) {
			split(l, a, " ")
			if (a[5] + 0 < ru) rn++	# the uptime went back: the next boot
			ru = a[5] + 0; nw = substr(l, 2, 16); gn = index(l, "] NOTE=GLITCH_LINES") ? 1 : 0
			if (index(l, "] EVENT=WIFI_STA_DISASSOC")) WD[rn, ++WN[rn]] = ru
			else if ((i = index(l, "] EVENT=KERNEL_ALERT | ")) && l ~ /WLC_E_(DEAUTH|DISASSOC)/) WD[rn, ++WN[rn]] = stamp(substr(l, i + 23))
		} else if (gn && l ~ /^  \[ *[0-9]+\.[0-9]+\] audio glitch: .*, newest packet [0-9]+ ms ago/) gap(substr(l, 3))
		else if (gn == 2 && l ~ /^  \[up [0-9]+\] [0-9]+ s: CPU [0-9]+% of /) { split(l, a, " "); GC[rn, GN[rn]] = a[6] + 0 }
	}
	# The phone leaving at the end of a drive makes a gap too: then its Wi-Fi link ends at about that time.
	function left(b, k,    i) {
		for (i = 1; i <= WN[b]; i++) if (WD[b, i] > GS[b, k] - 10 && WD[b, i] < GT[b, k] + 60) return 1
		return 0
	}
	function gaps_of(b,    i, k, n) {	# one line per drive, for its longest gap
		for (i = 1; i <= GN[b]; i++) if (!left(b, i)) { n++; if (!k || GA[b, i] > GA[b, k]) k = i }
		if (!n) return
		problem(GW[b, k], sprintf("no audio packets from the phone for %.1f s (at %.0f s)", GA[b, k], GT[b, k]) (n > 1 ? ", the longest of " n " such gaps" : "") (GC[b, k] == "" ? "" : ", CPU " GC[b, k] "% busy" (GC[b, k] < 25 ? ": it was the phone or the radio link, not a busy unit" : "")))
	}
	function usb(l,    p, id) {	# "[ 9.1] usb 1-1.2: New USB device found, idVendor=2357, idProduct=0138"
		if (l !~ /^\[ *[0-9]+\.[0-9]+\] usb [0-9.-]+: /) return
		p = substr(l, index(l, "] usb ") + 6); sub(/: .*$/, "", p)
		if (l ~ /: New USB device found, idVendor=[0-9a-f]+, idProduct=[0-9a-f]+/) {
			id = l; sub(/^.*idVendor=/, "", id); sub(/, idProduct=/, ":", id); id = substr(id, 1, 9)
			if (id in UW) UP[p] = 1; else delete UP[p]
		} else if (index(l, ": USB disconnect") && (p in UP)) { delete UP[p]; if (!un++) ut = stamp(l) }
	}
	function value(b, k) { return ((b, k) in M) ? sprintf("%.1f", M[b, k]) : "-" }
	function secs(hms) { return substr(hms, 1, 2) * 3600 + substr(hms, 4, 2) * 60 + substr(hms, 7, 2) }
	function wrap(s) { while (s < 0) s += 86400; while (s >= 86400) s -= 86400; return s }
	# "2026-12-26 18:58:59" and the uptime at that moment
	function dated(s, up) {
		if (s !~ /^20[0-9][0-9]-[0-9][0-9]-[0-9][0-9] [0-9][0-9]:[0-9][0-9]:[0-9][0-9]$/ || up !~ /^[0-9]/) return
		if (secs(substr(s, 12)) < up + 0) return	# the boot was the day before
		DT[++dn] = secs(substr(s, 12)) - up; DD[dn] = substr(s, 1, 10)
	}
	# The boot log. It starts anew at each boot, but a log with several boots is read as well.
	function read_boot(f,    l, n, b, up, last, stamps, m, p, a, c, i) {
		cur = 0
		while (n++ < 5000 && (getline l < f) > 0) {
			if (l !~ /^\[[0-9][0-9]:[0-9][0-9]:[0-9][0-9] up [0-9]+\.[0-9]+\] /) continue
			i = index(l, "] "); up = substr(l, 14, i - 14) + 0; m = substr(l, i + 2)
			if (!b || up < last - 5 || m ~ /^==== start at boot/) { b = ++nb; M[b, "bridge"] = up; stamps = 0; p = "" }
			if (m ~ /^==== start at boot.* version [A-Za-z0-9._-]+ ====$/) { c = split(m, a, " "); V[b] = a[c - 1] }
			last = up; LB[b] = up
			if (stamps++ < 4) ID[b] = ID[b] substr(l, 1, i)
			CK[b] = secs(substr(l, 2, 8)) - up
			if (m ~ /^wireless mode: (aa|carplay|both)/) { split(m, a, " "); MD[b] = a[3] }
			if (m ~ /^Wi-Fi driver loaded/) first(b, "driver", up)
			else if (m ~ /^AP on air/) first(b, "hotspot", up)
			else if (m ~ /^(the saved AP config|5 GHz AP on .*) did not come up/ || m ~ /^AP FAILED to come up/) { if (!AF[b]++) AT[b] = up }
			else if (m ~ /^USB Wi-Fi: the adapter is connected but did not start/) UF[b] = 1
			else if (m ~ /^the last [0-9]+ boots did not come up.* starting stock/) OFF[b] = 1
			else if (m ~ /^iap2bt started, pid [0-9]+$/) { p = substr(m, 21); P[b, p] = up }
			else if (m ~ /^bootrun done - iap2bt milestones/ && p != "") {
				c = split(m, a, " ")	# to 0.1 s, for when iap2bt.log is gone
				for (i = 1; i < c; i++) if (a[i] ~ /^[0-9]+\.[0-9]$/) {
					if (a[i+1] == "phone_bt_connected") B[b, "seen"] = P[b, p] + a[i]
					else if ((a[i+1] == "connect_after_bt" || a[i+1] == "connect_early") && !((b, "dialled") in B)) B[b, "dialled"] = P[b, p] + a[i]
					else if (a[i+1] == "tunnel_start" && !((b, "session") in B)) { B[b, "session"] = P[b, p] + a[i]; BK[b] = "CarPlay" }
					else if (a[i+1] == "aa_projection_active" && !((b, "session") in B)) { B[b, "session"] = P[b, p] + a[i]; BK[b] = "Android Auto" }
				}
			}
		}
		close(f)
		# The flight recorder saves copies, often of a boot that the history has too: add to that one.
		for (b = from; b <= nb; b++) {
			if (ID[b] in BY) { SAME[b] = BY[ID[b]]; cur = SAME[b] }
			else { BY[ID[b]] = b; ORDER[++on] = b; cur = b }
			reach(cur, LB[b])
		}
	}
	function read_iap2bt(f,    l, n, i, t, m, b, t0, p, met, late, prev, x) {
		t0 = -1
		while (n++ < 200000 && (getline l < f) > 0) {
			x = prev; prev = l
			# after 15 minutes only the sessions count: a long drive has tens of thousands of lines
			if (late && !index(l, "session") && !index(l, "projection") && !index(l, " mode=run ")) continue
			if (l !~ /^\[ *[0-9]+\.[0-9]+\] /) continue
			i = index(l, "] "); t = substr(l, 2, i - 2) + 0; m = substr(l, i + 2, 200)
			if (m ~ /^iap2bt .* mode=run .* pid=[0-9]+ /) {
				p = m; sub(/^.* pid=/, "", p); sub(/ .*$/, "", p)
				finish(b, t0, x)
				t0 = -1; met = late = 0
				for (b = nb; b >= from; b--) if ((b, p) in P) { t0 = P[b, p]; break }
				if (b in SAME) b = SAME[b]
				if ((b, p) in RD) t0 = -1	# the same log again, saved by the flight recorder
				RD[b, p] = 1
				continue
			}
			if (t0 < 0) continue
			if (m ~ /^tunnel: CarPlay session started/) opened(b, t0 + t, "CarPlay")
			else if (m ~ /^Android Auto wireless projection active/) opened(b, t0 + t, "Android Auto")
			else if (m ~ /^(tunnel: CarPlay session|Android Auto wireless projection) ended/) closed(b, t0 + t)
			else if (m ~ /^iAP2 session #[0-9]+ stalled \(/ && !SC[b]++) { SA[b] = t0 + t; SY[b] = index(m, "start_sent=false") ? 1 : 0 }
			if (t > 900) { late = 1; continue }
			if (m ~ /^phone Bluetooth connected/) first(b, "seen", t0 + t)
			else if (m ~ /^ConnectSPP\(/) { if (!met) first(b, "dialled", t0 + t) }	# later ones: after a drive
			else if (m ~ /^starting iAP2 session #1 \(new connection on channel /) { if (!((b, "dialled") in M)) first(b, "came", t0 + t) }
			else if (m ~ /^tunnel: CarPlay session started/) { met = 1; session(b, t0 + t, "CarPlay") }
			else if (m ~ /^Android Auto wireless projection active/) { met = 1; session(b, t0 + t, "Android Auto") }
		}
		finish(b, t0, prev)
		close(f)
	}
	function finish(b, t0, l,    t) {	# the last line of one iap2bt run
		t = stamp(l)
		if (t0 < 0 || t < 0) return
		reach(b, t0 + t); BT[b] = 1
		if (b in OP) { closed(b, LT[b]); OPEN[b] = DN[b] }
	}
	# The shim logs its "audio glitch" lines always, the flight recorder copies them only when it runs. Here:
	# the sound ran dry (margin below zero) because no packet had come for a while. A break of 3 s or more is
	# left to gaps_of() when there is a recording. One break can have several lines.
	function stutter(b, l, t,    age) {
		if (l !~ /, margin -[0-9]+ ms, newest packet [0-9]+ ms ago/) return
		age = l; sub(/^.*, newest packet /, "", age); age = age / 1000
		if (age < 0.3 || age > 600) return
		if (age >= 3) { if (t > LX[b]) { LG[b]++; LX[b] = t + 5; if (age > LA[b]) { LA[b] = age; LS[b] = t } } return }
		if (TN[b] && t - TT[b, TN[b]] < 5) { if (age > TA[b]) TA[b] = age; return }
		TT[b, ++TN[b]] = t; if (age > TA[b]) TA[b] = age
	}
	function stutters_of(b, w,    i, d, lo, hi) {
		if (LG[b] && !rn) problem(w, sprintf("no audio packets from the phone for %.1f s (at %.0f s)", LA[b], LS[b]) (LG[b] > 1 ? ", the longest of " LG[b] " such gaps" : ""))
		if (TN[b] < 3) return	# one or two happen in any drive, or when the phone leaves
		for (i = 2; i <= TN[b]; i++) { d = TT[b, i] - TT[b, i - 1]; if (i == 2 || d < lo) lo = d; if (d > hi) hi = d }
		problem(w, sprintf("the sound stopped for a moment %d times (first at %.0f s", TN[b], TT[b, 1]) (hi - lo <= hi / 10 ? sprintf(", about every %.0f s", (TT[b, TN[b]] - TT[b, 1]) / (TN[b] - 1)) : "") sprintf("): no audio packets from the phone for up to %.1f s, so it was the phone or the radio link", TA[b]))
	}
	function read_shim(f,    l, n, i, t, m, a, ua) {
		if (!cur || SH[cur] == 2) return
		SH[cur] = 1
		while (n++ < 20000 && (getline l < f) > 0) {
			if (l !~ /^\[ *[0-9]+\.[0-9]+\] /) continue
			i = index(l, "] "); t = substr(l, 2, i - 2) + 0; m = substr(l, i + 2, 60)
			reach(cur, t)
			if (m ~ /^AudioConverterDispose: [0-9]+ packets, /) {
				split(substr(l, i + 2), a, " "); AS[cur]++; AM[cur] += a[9]
			}
			if (m ~ /^audio glitch: count /) stutter(cur, l, t)
			# CarPlay Ultra: accepted for the session, then the phone asks for its uiSync stream
			if (m ~ /^enabledFeatures: \[/) ua = index(l, "uiSync") ? t : 0
			else if (m ~ /^session command "startSession"/ && !ua) ua = t	# the flight recorder may miss the line above
			else if (m ~ /^ultra: phone SETUP did not offer uiSync/) UN[cur] = 1
			else if (m ~ /^ultra: [0-9]+ rapid teardowns/) UB[cur] = 1
			else if (m ~ /^uiSync: SETUP /) {
				if (ua && t - ua > 10 && !(cur in UL)) UL[cur] = t - ua
				if (index(l, "CarPlay Ultra is off")) UR[cur] = t
				ua = 0
			}
			if (m ~ /^(screen|screen watch|picture): /) screen_line(cur, t, m, l)
			if (t > 900) continue
			if (m ~ /^session command "startSession"/) session(cur, t, "CarPlay")
			else if (m ~ /^stream: [0-9]+ packets/) first(cur, "audio", t)
			else if (m ~ /^picture: first video/) first(cur, "picture", t)
		}
		close(f)
	}
	function read_dir(d, r) {
		from = nb + 1
		read_boot(d "/iap2-bridge-boot.log")
		read_iap2bt(d "/iap2bt.log")
		if (r != "") { read_shim(r "/cpaac-prev.log"); read_shim(r "/cpaac.log"); if (SH[cur]) SH[cur] = 2 }
	}
	function heading(b,    s, i) {
		if (CK[b] > -30 && CK[b] < 30) return "boot (clock not set)"
		s = wrap(CK[b])
		for (i = dn; i >= 1; i--) if (DT[i] - s < 20 && s - DT[i] < 20) break
		return "boot " (i ? DD[i] " " : "") sprintf("%02d:%02d", int(s / 3600), int(s % 3600 / 60))
	}
	BEGIN {
		rn = 0; om = ENVIRON["ST_OM"]; run = ENVIRON["ST_RUN"]; now = ENVIRON["ST_NOW"]
		read_dir(om, run)
		for (h = 1; h <= 3; h++) read_dir(om "/history/prev-" h, "")
		for (h = 1; h <= 3; h++) {
			d = om "/history/prev-" h "/last-session"
			read_dir(d, d)
			s = u = ""
			if ((getline s < (d "/saved_at.txt")) > 0 && (getline u < (d "/saved_at.txt")) > 0) dated(s, u)
			close(d "/saved_at.txt")
		}
		f = om "/flight-recorder.log"
		while (n++ < 40000 && (getline s < f) > 0) {
			recorder(s)
			if (s ~ /^\[20[0-9-]+ [0-9:]+ \| up [0-9.]+s\]/) { split(s, a, " "); dated(substr(a[1], 2) " " a[2], a[5] + 0)
				i = index(s, "] EVENT=KERNEL_ALERT | "); if (i) crash(substr(s, 2, 16), substr(s, i + 23)) }
		}
		close(f)
		u = ""
		if ((getline u < "/proc/uptime") > 0) { split(u, a, " "); dated(now, a[1]) }

		c = on ? ORDER[1] : 0
		f = om "/iap2/usb-wifi/etc/usb-wifi"
		while ((getline s < f) > 0) { split(s, a, " "); UW[a[1]] = 1 }
		close(f)
		# Written again at each boot of a unit without Wi-Fi of its own; without an adapter it is the only log.
		f = om "/iap2-usb-watch.log"; n = 0
		while (n++ < 5000 && (getline s < f) > 0) {
			if (s !~ /^\[[0-9][0-9]:[0-9][0-9]:[0-9][0-9] up [0-9]+s\] /) continue
			split(s, a, " "); CK["usb"] = secs(substr(a[1], 2)) - (a[3] + 0); m = substr(s, index(s, "] ") + 2)
			if (m ~ /^waiting for one supported adapter \(sees: none\)/) uw = "no supported USB Wi-Fi adapter was found, wireless needs one in this car"
			else if (m ~ /^waiting for one supported adapter \(sees: multiple\)/) uw = "more than one USB Wi-Fi adapter was found, only one may be connected"
			else if (m ~ /^last [0-9]+ boots did not come up/) uw = "addioCable stayed off, because the boots before did not come up"
			else if (m ~ /^adapter check failed/) uw = "the check of the USB Wi-Fi adapter failed"
			else if (m ~ /^(boot: )?supported adapter present/) uw = ""
		}
		close(f)
		while (("dmesg 2>/dev/null" | getline s) > 0) if (index(s, "] usb ")) usb(s); else if (index(s, "segfault") || index(s, "Out of memory")) crash(c ? substr(heading(c), 6) : "this boot", s)
		f = ENVIRON["ST_FW"] "/cpu-top.log"
		while (c && (getline s < f) > 0)
			if (s ~ /^\[up [0-9]+\] [0-9]+ s: CPU [0-9]+% of [0-9]+ cores busy, percent of one core: [A-Za-z0-9_.:-]+ [0-9]+/) {
				split(s, a, " "); if (a[6] + 0 > cb) cb = a[6] + 0
				if (a[16] + 0 > ct) { ct = a[16] + 0; cp = a[15] }
			}
		close(f)

		f = ENVIRON["ST_LD"] "/backtrace/AppManager_deregister.txt"; n = 0
		while (n++ < 5000 && (getline s < f) > 0) ended(s)
		close(f)
		f = ENVIRON["ST_LD"] "/backtrace/AppManager_info.txt"; n = 0
		while (n++ < 20000 && (getline s < f) > 0) if (index(s, "rollbackTransition [1][")) rolled(s); else if (index(s, "requestShow AppId[")) wanted(s)
		close(f)
		f = ENVIRON["ST_IQ"] "/logs/carplay-taps.log"; n = 0
		while (n++ < 2000 && (getline s < f) > 0) tapped(s)
		close(f)

		# The filter for the cluster has a log of its own, started anew at each boot. Only when addioCable starts
		# at boot; the reason is one of these fixed texts, never the line itself.
		hs = ""
		if (c && !OFF[c] && isfile(om "/iap2/libhudshim.so") && isfile(om "/iap2/autostart") && !isfile(om "/iap2/nohudshim") && !isfile(om "/iap2/wiredboot")) {
			f = om "/iap2-hudshim.log"; n = 0; hs = "it was never started"
			while (n++ < 200 && (getline s < f) > 0) {
				if (!(i = index(s, "] hudshim early: "))) continue
				m = substr(s, i + 17)
				if (m ~ /^ON - /) hs = ""
				else if (m ~ /^shim bound over/) hs = "micommanager did not take it"
				else if (m ~ /did not map the shim in time/) hs = "micommanager did not take it"
				else if (m ~ /too late, left stock/) hs = "micommanager was running already"
				else if (m ~ /did not fully come up/) hs = "the last boots with it did not fully come up"
				else if (m ~ /^unsupported libdlt/) hs = "the libdlt of this firmware is not known"
				else if (m ~ /^sha check failed/) hs = "its files failed the check"
				else if (m ~ /^bind FAILED/) hs = "it could not be bound"
				else if (m ~ /^this build has no/) hs = ""
			}
			close(f)
		}

		for (b in OPEN) DE[b, OPEN[b]] = LT[b]	# still on: the CarPlay log can go on longer than iap2bt.log
		print "== Problems found (newest boot first) =="
		if (uw != "") problem(substr(heading("usb"), 6), uw)
		if (hs != "") problem(substr(heading(c), 6), "the cluster filter is not active (" hs "): the compass of the built-in navigation can blink over the turn arrows")
		if (un) problem(c ? substr(heading(c), 6) : "this boot", "the USB Wi-Fi adapter was disconnected" (un > 1 ? " " un " times, first" : "") sprintf(" %.0f s after power-on", ut))
		for (o = 1; o <= on && o <= 10; o++) {
			b = ORDER[o]; w = substr(heading(b), 6)
			if (OFF[b]) problem(w, "addioCable stayed off, because the boots before did not come up")
			if (UF[b]) problem(w, "the USB Wi-Fi adapter is connected, but did not start")
			if (AF[b] && !((b, "hotspot") in M)) problem(w, "the hotspot never came up: " AF[b] (AF[b] == 1 ? " try" : " tries") " failed, the first at " sprintf("%.1f s", AT[b]))
			else if (AF[b]) problem(w, "the hotspot came up only at " value(b, "hotspot") " s, after " AF[b] " failed " (AF[b] == 1 ? "try" : "tries"))
			if (BT[b] && !DN[b] && !AF[b] && (b, "seen") in M && LT[b] - M[b, "seen"] > 60)
				problem(w, "the phone was on Bluetooth, but no CarPlay or Android Auto session started in " span(LT[b] - M[b, "seen"]) (MD[b] == "aa" ? ": the wireless mode was Android Auto only, an iPhone gets no CarPlay in it" : MD[b] == "carplay" ? ": the wireless mode was CarPlay only, an Android phone gets nothing in it" : ""))
			if (SC[b]) problem(w, "the start of CarPlay stalled " (SC[b] == 1 ? "" : SC[b] " times, first ") sprintf("at %.0f s", SA[b]) (SY[b] ? ": the phone never asked to start CarPlay" : ": the phone got the Wi-Fi details, but no session came"))
			if (UN[b]) problem(w, "CarPlay Ultra was chosen, but the iPhone did not offer it: on the iPhone use Forget This Car, then pair again with mobile data on")
			if (UB[b]) problem(w, "CarPlay Ultra fell back to Classic after sessions that ended at once")
			if (b in UL) problem(w, sprintf("the iPhone asked for the CarPlay Ultra stream only %.0f s after the session started", UL[b]))
			if (UR[b]) problem(w, sprintf("the CarPlay Ultra stream was refused at %.0f s, because Ultra was off by then: the phone may end the session", UR[b]))
			for (i = 1; i <= DN[b]; i++) {
				t = DE[b, i] - DS[b, i]
				if (t < 10 && OPEN[b] != i) problem(w, sprintf("a %s session ended after %.1f s (at %.1f s)", DK[b], t, DE[b, i]))
				else if (i < DN[b]) problem(w, sprintf("%s was gone for %s (from %.0f s)", DK[b], span(DS[b, i + 1] - DE[b, i]), DE[b, i]))
			}
			if (AM[b]) problem(w, AM[b] " audio packets could not be decoded")
			stutters_of(b, w)
			ended_of(b)
			if (RB[b]) problem(w, "the car could not show CarPlay / Android Auto " (RB[b] == 1 ? "once" : RB[b] " times") sprintf(", at %.0f s", RF[b]) (RB[b] > 1 ? sprintf(" to %.0f s", RL[b]) : "") " after power-on: no picture came within 10 s, and the screen went back")
		}
		for (b = rn; b >= 0 && b > rn - 10; b--) gaps_of(b)
		for (i = cn; i > 0 && i > cn - 8; i--) problem(CW[i], CT[i])
		if (!np) print "none"
		print "Only known patterns are searched, so \"none\" does not prove that all was well. A gap can also be the"
		print "driver switching CarPlay or Wi-Fi off."
		print ""

		print "== Start times (seconds since power-on, newest boot first) =="
		if (!on) print "no boot log found"
		for (o = 1; o <= on && o <= 10; o++) {
			b = ORDER[o]
			if (!((b, "seen") in M) && (b, "seen") in B) M[b, "seen"] = B[b, "seen"]
			if (!((b, "session") in M) && (b, "session") in B) { M[b, "session"] = B[b, "session"]; K[b] = BK[b] }
			if (!((b, "dialled") in M) && (b, "dialled") in B) M[b, "dialled"] = B[b, "dialled"]
			line = heading(b) "  bridge " value(b, "bridge") "  driver " value(b, "driver") "  hotspot " value(b, "hotspot")
			line = line "  phone on Bluetooth " value(b, "seen") "  phone dialled " value(b, "dialled") "  session " value(b, "session")
			if (b in K) {
				again = 0	# a first session that ended at once: the driver sees the next one
				for (i = 1; i <= SN[b]; i++) if (S[b, i] > M[b, "session"] + 2 && S[b, i] < M[b, "session"] + 60 && (!again || S[b, i] < again)) again = S[b, i]
				line = line " (" K[b] (again ? sprintf(", again at %.1f", again) : "") ")"
			}
			print line "  picture " value(b, "picture") "  audio " value(b, "audio") ((b, "came") in M ? "  phone connected by itself " value(b, "came") : "") (b in V ? "  addioCable " V[b] : "")
		}
		print "- = not in the logs, or later than 15 minutes. picture = first video from the phone (not yet"
		print "drawn), audio = first sound played over CarPlay; for earlier boots only the flight recorder saves them."
		print "phone connected by itself = the car had not dialled it yet, for example because it came later."
		print ""

		print "== CarPlay requests in order (seconds since power-on, newest boot first) =="
		for (o = n = 0; o++ < on && o <= 10;) if (EC[ORDER[o]]) { n++; print "start " substr(heading(ORDER[o]), 6); events_of(ORDER[o]) }
		if (!n) print "none in the logs"
		print ""

		print "== Drives (newest first) =="
		if (!on) print "no boot log found"
		for (o = 1; o <= on && o <= 10; o++) {
			b = ORDER[o]; t = gone = gaps = 0
			for (i = 1; i <= DN[b]; i++) {
				t += DE[b, i] - DS[b, i]
				if (i < DN[b] && DE[b, i] - DS[b, i] >= 10) { gaps++; gone += DS[b, i + 1] - DE[b, i] }
			}
			line = "drive " substr(heading(b), 6) "  "
			if (DN[b]) line = line DK[b] " for " span(t) (gaps ? ", interrupted " gaps "x for " span(gone) " in all" : ", no interruption") (OPEN[b] == DN[b] ? ", still on at the end of the log" : "")
			# BusyBox 1.23 takes a name before " (" for a function call, hence the ""
			else line = line "" (BT[b] ? "no session" : "sessions unknown (the start of iap2bt.log is missing)")
			if (AS[b]) line = line "  audio: " AS[b] " streams, " AM[b] + 0 " bad packets"
			if (o == 1 && cb) line = line "  CPU up to " cb "% busy, " cp " up to " ct "% of a core"
			print line "  logs reach " span(LT[b])
		}
	}' < /dev/null 2>/dev/null
}

if [ "${1:-}" = "--redact-stdin" ]; then
	redact_stream
	exit 0
fi
if [ "${1:-}" = "--overview" ]; then
	start_times
	exit 0
fi
# Collecting keeps both cores busy for minutes, often while CarPlay is running: let audio and video go first.
case "${1:-}" in --install-popup|--collect-start-popup|--popup-only) ;; *) renice -n 15 -p $$ > /dev/null 2>&1 || true ;; esac

POPUP_ONLY=0
START_POPUP_ONLY=0
INSTALL_STAGE=""
if [ "${1:-}" = "--install-popup" ]; then	# start|done|failed <version> <usb_root>
	INSTALL_STAGE=${2:-}; INSTALL_VER=${3:-}
	[ $# -ge 3 ] && shift 3
fi
if [ "${1:-}" = "--popup-only" ]; then
	POPUP_ONLY=1
	shift
elif [ "${1:-}" = "--collect-start-popup" ]; then
	START_POPUP_ONLY=1
	shift
fi

USB=${1:-}
if [ -z "$USB" ] || [ ! -d "$USB" ]; then
	echo "usage: $0 [--popup-only|--collect-start-popup] <usb_root>" >&2
	exit 1
fi

usb_is_ignored() {
	[ -n "${1:-}" ] || return 1
	[ -e "$1/.ioniqapp-ignore" ] || [ -e "$1/ioniqapp-ignore" ] || \
	[ -e "$1/.ioniqapp-ignore.txt" ] || [ -e "$1/ioniqapp-ignore.txt" ]
}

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

popup_bus() {	# fails when there is no bus to show a pop-up on
	[ "${COLLECT_NO_POPUP:-0}" = "1" ] && return 1
	command -v dbus-send >/dev/null 2>&1 || return 1
	[ -f /tmp/session_appmgr.env ] && . /tmp/session_appmgr.env 2>/dev/null || true
	[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || DBUS_SESSION_BUS_ADDRESS=$(cat /tmp/session_appmgr 2>/dev/null)
	if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
		for _sp in $(pidof NotificationManager ApplicationManager AppHomeScreen 2>/dev/null); do
			[ -r "/proc/$_sp/environ" ] || continue
			DBUS_SESSION_BUS_ADDRESS=$(tr '\0' '\n' < "/proc/$_sp/environ" 2>/dev/null | sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p' | head -n 1)
			[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && break
		done
	fi
	[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || return 1
	export DBUS_SESSION_BUS_ADDRESS
}

popup_lang() {	# -> _lang
	_lang="en"
	if [ -f "$RW_OM/iap2/lang.conf" ]; then
		_l=$(sed -n 's/^[[:space:]]*\(LANG=\)*\([a-zA-Z]*\).*/\2/p' "$RW_OM/iap2/lang.conf" 2>/dev/null | head -n 1 | tr 'A-Z' 'a-z')
		[ -n "$_l" ] && _lang="$_l"
	elif [ -f /rw_data/ioniqapp/settings.conf ]; then
		_l=$(sed -n 's/^LANG=\([a-zA-Z]*\).*/\1/p' /rw_data/ioniqapp/settings.conf 2>/dev/null | head -n 1 | tr 'A-Z' 'a-z')
		[ -n "$_l" ] && _lang="$_l"
	fi
}

popup_send() {	# <title> <body> <ms>
	_T=$1; _B=$2; _MS=$3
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

show_popup() {
	popup_bus || return 0
	popup_lang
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
			sk*)
				_T="addioCable + IONIQ Tools - Logy pripravené"
				_B="Oba diagnostické reporty uložené na USB (bez hesiel a súkromných údajov). USB kľúč môžete vytiahnuť."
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
			sk*)
				_T="addioCable - Logy pripravené"
				_B="Diagnostický report uložený na USB (bez hesiel a súkromných údajov). USB kľúč môžete vytiahnuť."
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
	popup_send "$_T" "$_B" 10000
}

# What the USB install is doing: the checks and copying take minutes, with nothing else on the screen.
install_popup() {
	popup_bus || return 0
	popup_lang
	_v=addioCable${INSTALL_VER:+ $INSTALL_VER}
	case "$_lang:$INSTALL_STAGE" in
		de*:start) _T="$_v wird installiert"; _B="Bitte nichts berühren, den USB-Stick nicht abziehen und das Auto nicht ausschalten. Es dauert 2-4 Minuten, danach startet der Bildschirm von selbst neu." ;;
		de*:done) _T="$_v installiert"; _B="Der Bildschirm startet jetzt von selbst neu. Danach kann der USB-Stick abgezogen werden." ;;
		de*:*) _T="$_v wurde nicht installiert"; _B="Die Installation wurde abgebrochen. Der Grund steht in INSTALL.log und CONTROL.log auf dem USB-Stick." ;;
		fr*:start) _T="Installation de $_v"; _B="Ne touchez à rien, ne retirez pas la clé USB et ne coupez pas la voiture. Cela prend 2 à 4 minutes, puis l'écran redémarre tout seul." ;;
		fr*:done) _T="$_v installé"; _B="L'écran redémarre maintenant tout seul. Vous pourrez ensuite retirer la clé USB." ;;
		fr*:*) _T="$_v n'a pas été installé"; _B="L'installation s'est arrêtée. La raison est dans INSTALL.log et CONTROL.log sur la clé USB." ;;
		it*:start) _T="Installazione di $_v"; _B="Non toccare nulla, non rimuovere la chiavetta USB e non spegnere l'auto. Ci vogliono 2-4 minuti, poi lo schermo si riavvia da solo." ;;
		it*:done) _T="$_v installato"; _B="Lo schermo ora si riavvia da solo. Dopo puoi rimuovere la chiavetta USB." ;;
		it*:*) _T="$_v non è stato installato"; _B="L'installazione si è interrotta. Il motivo è in INSTALL.log e CONTROL.log sulla chiavetta USB." ;;
		sv*:start) _T="Installerar $_v"; _B="Rör ingenting, ta inte ut USB-minnet och stäng inte av bilen. Det tar 2-4 minuter, sedan startar skärmen om av sig själv." ;;
		sv*:done) _T="$_v installerat"; _B="Skärmen startar nu om av sig själv. Därefter kan du ta ut USB-minnet." ;;
		sv*:*) _T="$_v installerades inte"; _B="Installationen avbröts. Orsaken finns i INSTALL.log och CONTROL.log på USB-minnet." ;;
		tr*:start) _T="$_v yükleniyor"; _B="Lütfen hiçbir şeye dokunmayın, USB belleği çıkarmayın ve aracı kapatmayın. 2-4 dakika sürer, sonra ekran kendiliğinden yeniden başlar." ;;
		tr*:done) _T="$_v yüklendi"; _B="Ekran şimdi kendiliğinden yeniden başlıyor. Sonra USB belleği çıkarabilirsiniz." ;;
		tr*:*) _T="$_v yüklenmedi"; _B="Yükleme durdu. Nedeni USB bellekteki INSTALL.log ve CONTROL.log dosyalarında yazıyor." ;;
		pl*:start) _T="Trwa instalacja $_v"; _B="Niczego nie dotykaj, nie wyjmuj pendrive'a i nie wyłączaj auta. Potrwa to 2-4 minuty, potem ekran sam uruchomi się ponownie." ;;
		pl*:done) _T="Zainstalowano $_v"; _B="Ekran zaraz sam uruchomi się ponownie. Potem możesz wyjąć pendrive." ;;
		pl*:*) _T="Nie zainstalowano $_v"; _B="Instalacja została przerwana. Powód jest w plikach INSTALL.log i CONTROL.log na pendrivie." ;;
		sk*:start) _T="Inštaluje sa $_v"; _B="Ničoho sa nedotýkajte, nevyťahujte USB kľúč a nevypínajte auto. Potrvá to 2-4 minúty, potom sa obrazovka sama reštartuje." ;;
		sk*:done) _T="$_v nainštalované"; _B="Obrazovka sa teraz sama reštartuje. Potom môžete USB kľúč vytiahnuť." ;;
		sk*:*) _T="$_v sa nenainštalovalo"; _B="Inštalácia sa zastavila. Dôvod je v súboroch INSTALL.log a CONTROL.log na USB kľúči." ;;
		es*:start) _T="Instalando $_v"; _B="No toque nada, no retire la memoria USB ni apague el coche. Tarda de 2 a 4 minutos y después la pantalla se reinicia sola." ;;
		es*:done) _T="$_v instalado"; _B="La pantalla se reinicia ahora sola. Después puede retirar la memoria USB." ;;
		es*:*) _T="$_v no se ha instalado"; _B="La instalación se ha detenido. El motivo está en INSTALL.log y CONTROL.log en la memoria USB." ;;
		*:start) _T="Installing $_v"; _B="Please do not touch anything, unplug the USB stick or switch the car off. It takes 2-4 minutes, then the screen restarts by itself." ;;
		*:done) _T="$_v installed"; _B="The screen now restarts by itself. You can unplug the USB stick after that." ;;
		*) _T="$_v was not installed"; _B="The installation stopped. The reason is in INSTALL.log and CONTROL.log on the USB stick." ;;
	esac
	case "$INSTALL_STAGE" in start) popup_send "$_T" "$_B" 60000 ;; *) popup_send "$_T" "$_B" 10000 ;; esac
}

show_start_popup() {
	popup_bus || return 0
	popup_lang
	case "$_lang" in
		da*)
			_T="addioCable - Indsamler logfiler"
			_B="Indsamler diagnoselogfiler til USB (ca. 20 til 45 sekunder). Lad USB-nøglen sidde i, indtil en pop-up bekræfter, at den kan tages ud."
			;;
		de*)
			_T="addioCable - Logs werden gesammelt"
			_B="Diagnose-Logs werden auf USB gespeichert (ca. 20 bis 45 Sekunden). Bitte den USB-Stick eingesteckt lassen, bis ein Hinweis das Abziehen erlaubt."
			;;
		fr*)
			_T="addioCable - Collecte des logs"
			_B="Collecte des logs de diagnostic sur USB (environ 20 à 45 secondes). Laissez la clé USB branchée jusqu'au message confirmant que vous pouvez la retirer."
			;;
		it*)
			_T="addioCable - Raccolta log"
			_B="Raccolta dei log diagnostici su USB (circa 20-45 secondi). Lascia inserita la chiavetta USB finché un avviso conferma che puoi rimuoverla."
			;;
		sv*)
			_T="addioCable - Samlar loggar"
			_B="Samlar diagnosloggar till USB (cirka 20 till 45 sekunder). Låt USB-minnet sitta kvar tills en popup bekräftar att det kan tas ut."
			;;
		tr*)
			_T="addioCable - Günlükler Toplanıyor"
			_B="Tanılama günlükleri USB belleğe kaydediliyor (yaklaşık 20 ile 45 saniye). Güvenle çıkarabileceğinizi bildiren uyarı çıkana kadar USB belleği takılı bırakın."
			;;
		pl*)
			_T="addioCable - Zbieranie logów"
			_B="Zbieranie logów diagnostycznych na USB (ok. 20 do 45 sekund). Nie wyjmuj pendrive'a, dopóki komunikat nie potwierdzi zakończenia."
			;;
		sk*)
			_T="addioCable - Zbieranie logov"
			_B="Zbieranie diagnostických logov na USB (približne 20 až 45 sekúnd). Nechajte USB kľúč zapojený, kým okno nepotvrdí, že ho možno vytiahnuť."
			;;
		es*)
			_T="addioCable - Recopilando registros"
			_B="Recopilando registros de diagnóstico en USB (unos 20 a 45 segundos). Deja la memoria USB conectada hasta que un aviso confirme que puedes retirarla."
			;;
		*)
			_T="addioCable - Collecting Logs"
			_B="Collecting diagnostic logs to USB (about 20 to 45 seconds). Please leave the USB stick plugged in until a pop-up confirms it is safe to unplug."
			;;
	esac
	popup_send "$_T" "$_B" 9000
}

if [ -n "$INSTALL_STAGE" ]; then
	install_popup
	exit 0
fi
if [ "$POPUP_ONLY" = "1" ]; then
	show_popup
	exit 0
fi
if [ "$START_POPUP_ONLY" = "1" ]; then
	show_start_popup
	exit 0
fi
if usb_is_ignored "$USB"; then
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

redact_file() {	# <source> <result> [max bytes] [name of the source for the index]
	_src=$1; _dst=$2; _max=${3:-0}
	[ -f "$_src" ] || return 0
	if [ "$_max" -gt 0 ] 2>/dev/null && [ "$(wc -c < "$_src")" -gt "$_max" ]; then
		printf '%s\tend\t%s\n' "${_dst##*/}" "${4:-$_src}" >> "$STAGE/index.tmp"
		# Drop the first line: tail can cut off the label the filter needs.
		tail -c "$_max" "$_src" 2>/dev/null | sed 1d | redact_stream > "$_dst"
	else
		printf '%s\tall\t%s\n' "${_dst##*/}" "${4:-$_src}" >> "$STAGE/index.tmp"
		redact_stream < "$_src" > "$_dst"
	fi
}

# ---- 1. Build 01-summary.txt ---------------------------------------------------------------
{
	echo "=== addioCable Diagnostic Summary ==="
	echo "Timestamp: $(date 2>/dev/null || echo unknown)"
	echo "Uptime: $(cat /proc/uptime 2>/dev/null || echo unknown)"
	echo "Kernel: $(uname -a 2>/dev/null || echo unknown)"
	echo "Shell: $(readlink -f /bin/sh 2>/dev/null || echo unknown)"
	echo ""

	echo "== Installed addioCable Hashes =="
	echo "version: $(addio_version)"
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
	for cf in "$RW_OM/iap2/mode.conf" "$RUN_DIR/mode" "$RW_OM/mode-changes.log" "$RW_OM/iap2/extra.conf" "$RW_OM/iap2_extra.conf" \
	          "$RW_OM/iap2/scale.conf" "$RUN_DIR/cpaac.scale" "$RW_OM/iap2/corners.conf" "$RUN_DIR/cpaac.corners" \
	          "$RW_OM/iap2/dock.conf" "$RUN_DIR/cpaac.dock" "$RW_OM/iap2/rhd" "$RW_OM/iap2/vs_rhd" "$RW_OM/iap2/rhd.conf" "$RW_OM/iap2/rhd.cache" "$RUN_DIR/cpaac.rhd" "$RW_OM/iap2/vs_split" "$RUN_DIR/cpaac.split" "$RUN_DIR/cpaac.ids" \
	          "$RW_OM/iap2/vs_cmd" "$RW_OM/iap2/vs_seats" "$RW_OM/iap2/vs_kept" "$RUN_DIR/vs-cmd" "$RUN_DIR/vs-climate" \
	          "$RW_OM/iap2/boot.trial" "$RW_OM/iap2/hudshim.trial" "$RW_OM/iap2/phones.cache" "$RW_OM/iap2/aa_dhu" "$RUN_DIR/aa.dhu" "$RW_OM/iap2/aa_gal" "$RUN_DIR/aa.gal"; do
		if [ -f "$cf" ]; then
			echo "-- $cf --"
			cat "$cf" 2>/dev/null
		fi
	done
	echo "-- flags --"
	ls -la "$RW_OM/iap2/autostart" "$RW_OM/iap2/nohudshim" "$RW_OM/iap2/wiredboot" "$RW_OM/iap2/display.conf" "$RW_OM/iap2/display_stock" \
	       "$RW_OM/iap2/vs_listen" "$RW_OM/iap2/vs_classic" "$RW_OM/iap2/vs_apps" "$RW_OM/iap2/vs_ultra" "$RW_OM/iap2/vs_radio" "$RW_OM/iap2/multitouch" "$RW_OM/iap2/rhd.conf" "$RW_OM/iap2/rhd.cache" "$RW_OM/iap2/max20037_sdp" "$RW_OM/iap2/aa_dhu" \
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
		echo "-- wl status/rate/chanspec/chanim_mode/bw_cap/vhtmode/mpc/PM/wme_apsd/scansuppress/ampdu_mpdu/ampdu_ba_wsize/ampdu_tx/ampdu_rx/ampdu_manual_mode/ampdu_txaggr/ampdu_rxaggr/txbf/frameburst/chanim_stats/assoclist --"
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
		wl -i wlan0 ampdu_tx 2>&1 || true
		wl -i wlan0 ampdu_rx 2>&1 || true
		wl -i wlan0 ampdu_manual_mode 2>&1 || true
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
	[ -f "$RW_OM/ev-capacity" ] && { echo "-- ev-capacity --"; cat "$RW_OM/ev-capacity" 2>/dev/null; }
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

start_times > "$STAGE/00-overview.txt" || true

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
		redact_stream > "$STAGE/logs/saved-${_cf##*/}"
done

redact_bg "$RUN_DIR/cpaac.log" "$STAGE/logs/cpaac-run.log" 393216
redact_bg "$RUN_DIR/cpaac-prev.log" "$STAGE/logs/cpaac-prev.log" 262144
redact_bg "$RUN_DIR/cpaac-ultra.log" "$STAGE/logs/cpaac-ultra.log" 262144
# What the phone asked for and set in CarPlay Ultra: the start and the end of a long drive
if [ -f "$RUN_DIR/iap2vs.log" ]; then
	if [ "$(wc -l < "$RUN_DIR/iap2vs.log")" -le 5000 ]; then
		redact_bg "$RUN_DIR/iap2vs.log" "$STAGE/logs/iap2vs.log"
	else
		{ head -n 1500 "$RUN_DIR/iap2vs.log"; echo "[... cut ...]"; tail -n 3500 "$RUN_DIR/iap2vs.log"; } > "$STAGE/iap2vs.tmp" 2>/dev/null
		redact_bg "$STAGE/iap2vs.tmp" "$STAGE/logs/iap2vs.log" 0 "$RUN_DIR/iap2vs.log (start and end)"
	fi
fi
redact_bg "$RUN_DIR/hud-shim.log" "$STAGE/logs/hud-shim.log" 262144
for _btf in aprojection_backtrace.txt AppManager_deregister.txt AppManager_backtrace.txt AppManager_info.txt; do
	if [ -f "$LOG_DATA/backtrace/$_btf" ]; then
		# AppManager_info.txt has the screen requests of several days; one drive can fill 64 KB
		_btn=65536; [ "$_btf" = AppManager_info.txt ] && _btn=393216
		tail -c "$_btn" "$LOG_DATA/backtrace/$_btf" 2>/dev/null | tr -cd '\11\12\15\40-\176' | redact_stream > "$STAGE/logs/${_btf%.txt}.log"
	fi
done
if [ -f "$RUN_DIR/iap2-chanmon.log" ]; then
	redact_bg "$RUN_DIR/iap2-chanmon.log" "$STAGE/logs/iap2-chanmon.log" 262144
elif [ -f "$RW_OM/iap2-chanmon.log" ]; then
	redact_bg "$RW_OM/iap2-chanmon.log" "$STAGE/logs/iap2-chanmon.log" 262144
fi

redact_wait
rm -f "$STAGE/iap2vs.tmp"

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
		  | tail -n 500 | redact_stream > "$STAGE/logs/dlt-projection-bt-wifi.log"
		}
		dlt_cluster() {
			grep -aE 'MMUS.*WRITE Data|04 cc|04 e8|06 3e|06 e7|01 15|01 23|01 e7|04 9b|sendTurnData|sendCluster|PE02|AppNavi|NaviInfo|TurnByTurn' \
		  | tail -n 300 | redact_stream > "$STAGE/logs/dlt-cluster-tbt-can.log"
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
} | redact_stream > "$STAGE/logs/kernel-and-crashes.log"

# ---- Index: what each file of the archive is --------------------------------------------------
{
	echo "addioCable logs"
	echo "Version:  $(addio_version)"
	echo "Firmware: $(head -n 1 "$ETC_DIR/version.txt" 2>/dev/null | tr -d '\r\n')"
	echo "Taken:    $(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null), $(cut -d' ' -f1 /proc/uptime 2>/dev/null) s after power-on"
	echo ""
	echo "Times in the logs: [HH:MM:SS up N] = clock of the car and seconds since power-on. iap2bt.log counts from the start"
	echo "of iap2bt, cpaac*.log from power-on. The clock can be wrong until the car has the time; the seconds are not."
	echo "Private data is masked. \"end\" = only the last part of a long file is here."
	echo ""
	printf '%-40s %9s  %-5s %s\n' FILE BYTES PART SOURCE
	for _if in "$STAGE"/logs/*; do
		[ -f "$_if" ] || continue
		_in=${_if##*/}
		_is=$(IX="$_in" awk -F '\t' '$1 == ENVIRON["IX"] { s = $2 "\t" $3 } END { print s }' "$STAGE/index.tmp" 2>/dev/null)
		[ -n "$_is" ] || _is="-	made for this report"
		printf '%-40s %9s  %-5s %s\n' "$_in" "$(wc -c < "$_if" | tr -d ' ')" "${_is%%	*}" "${_is#*	}"
	done
} | redact_stream > "$STAGE/00-index.txt"
rm -f "$STAGE/index.tmp"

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
	cat "$STAGE/00-overview.txt" 2>/dev/null
	echo ""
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
	append_section "iap2-hudshim.log" "$STAGE/logs/iap2-hudshim.log" 4096
	append_section "hud-shim.log" "$STAGE/logs/hud-shim.log" 32768
	for _af in iap2-ap.log iap2-wpa5.log iap2-dhcp.log; do
		append_section "$_af" "$STAGE/logs/$_af" 24576
	done
	append_section "flight-recorder.log" "$STAGE/logs/flight-recorder.log" 32768
	append_section "flight-telemetry.tsv (tail)" "$STAGE/logs/flight-telemetry.tsv" 16384
	append_section "flight-cpu-top.log (tail)" "$STAGE/logs/flight-cpu-top.log" 16384
	append_section "dlt-projection-bt-wifi.log" "$STAGE/logs/dlt-projection-bt-wifi.log" 49152
	append_section "dlt-cluster-tbt-can.log" "$STAGE/logs/dlt-cluster-tbt-can.log" 32768
	append_section "kernel-and-crashes.log" "$STAGE/logs/kernel-and-crashes.log" 40960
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
addioCable: $(addio_version)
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
