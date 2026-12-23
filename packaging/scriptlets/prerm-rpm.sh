#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -e

# RPM passes 0 for erase and 1 for upgrade.
# Remove modules only while vendor definitions still exist.
[ "${1:-}" = 0 ] || exit 0

AUTHSELECT_PREVIOUS=/etc/gaze/authselect.previous

is_suse() {
	[ -r /etc/os-release ] || return 1
	(
		# shellcheck disable=SC1091
		. /etc/os-release
		case "${ID:-} ${ID_LIKE:-}" in
			*opensuse*|*suse*) exit 0 ;;
			*) exit 1 ;;
		esac
	)
}

remove_pam_suse() {
	command -v pam-config >/dev/null 2>&1 || return 0
	pam-config -d --gaze >/dev/null 2>&1 || true
	pam-config -d --gaze_grosshack >/dev/null 2>&1 || true
}

select_authselect_profile() {
	# shellcheck disable=SC2086
	authselect select "$profile" $features >/dev/null 2>&1 && return 0
	# One feature the profile no longer supports must not cost the others.
	authselect select "$profile" >/dev/null 2>&1 || return 1
	for feature in $features; do
		authselect enable-feature "$feature" >/dev/null 2>&1 || true
	done
}

restore_authselect() {
	command -v authselect >/dev/null 2>&1 || return 0
	current="$(authselect current --raw 2>/dev/null || true)"
	case "${current%% *}" in
		gaze) ;;
		custom/gaze) [ ! -d /etc/authselect/custom/gaze ] || return 0 ;;
		*)
			rm -f "$AUTHSELECT_PREVIOUS" || true
			return 0
			;;
	esac

	profile=""
	features=""
	if [ -f "$AUTHSELECT_PREVIOUS" ]; then
		profile="$(sed -n 's/^Profile ID:[[:space:]]*//p' "$AUTHSELECT_PREVIOUS" || true)"
		features="$(sed -n 's/^- //p' "$AUTHSELECT_PREVIOUS" | tr '\n' ' ' || true)"
	fi
	case "$profile" in
		gaze|custom/gaze) profile="" ;;
	esac
	if [ -z "$profile" ] || ! authselect show "$profile" >/dev/null 2>&1; then
		profile=sssd
		if authselect list 2>/dev/null | grep -q '^- local[[:space:]]'; then
			profile=local
		fi
		features="$(printf '%s\n' "$current" | tr ' ' '\n' | sed '1d; /^with-face/d' | tr '\n' ' ')"
	fi

	# Selecting a profile overwrites PAM files the admin put in place of the generated ones.
	if authselect check >/dev/null 2>&1 && select_authselect_profile; then
		rm -f "$AUTHSELECT_PREVIOUS" || true
		return 0
	fi
	printf '\n\033[1;33m[Gaze Notice]\033[0m Could not switch authselect back to the "%s" profile.\n' "$profile" >&2
	printf 'Passwords keep working, but authselect still points at the removed Gaze profile.\n' >&2
	printf 'PAM files you replaced by hand are left alone. Running "sudo authselect select %s --force"\nrepairs this and overwrites those files.\n\n' "$profile${features:+ ${features% }}" >&2
}

if is_suse; then
	remove_pam_suse
else
	restore_authselect
fi

rm -f /etc/gaze/config.toml.rpmnew || true
