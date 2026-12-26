#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -e

cpu_lacks_avx2() {
	case "$(uname -m)" in
		x86_64) ;;
		*) return 1 ;;
	esac
	! grep -qw avx2 /proc/cpuinfo 2>/dev/null
}

warn_missing_avx2() {
	cpu_lacks_avx2 || return 0
	printf '\n\033[1;33m[Gaze Notice]\033[0m This CPU does not support AVX2.\n' >&2
	printf 'The gazed daemon cannot run here: it would crash with an illegal instruction\n' >&2
	printf 'on every start. The CLI and PAM modules are installed, but face authentication\n' >&2
	printf 'will not work. gazed has been left stopped.\n' >&2
	printf 'See https://gaze.gundulabs.com/guide/troubleshooting\n\n' >&2
}

check_deprecated_pam_grosshack() {
	if [ -d /etc/pam.d ] && grep -rnE '^[[:space:]]*[^#].*pam_gaze_grosshack\.so' /etc/pam.d/ >/dev/null 2>&1; then
		printf '\n\033[1;33m[Gaze Notice]\033[0m Found legacy pam_gaze_grosshack.so in /etc/pam.d/:\n' >&2
		grep -rnE '^[[:space:]]*[^#].*pam_gaze_grosshack\.so' /etc/pam.d/ 2>/dev/null | head -n 5 | sed 's/^/  /' >&2
		printf 'This module is deprecated and will be removed in a future release.\n' >&2
		printf 'Please update your PAM configuration to use: pam_gaze.so simultaneous\n' >&2
		printf 'Run "gaze doctor" for more information.\n\n' >&2
	fi
}

check_deprecated_pam_grosshack
warn_missing_avx2

# Tumbleweed manages common-* with pam-config instead of authselect.
# Keep the shared RPM script valid for both distro families.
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

configure_pam_suse() {
	# Only SUSE builds install this vendor definition.
	command -v pam-config >/dev/null 2>&1 || return 0
	[ -e /etc/gaze/pam.optout ] && return 0
	[ -f /usr/lib/pam-config.d/gaze.conf ] || return 0

	# pam-config always writes pam_unix as required, so the retry line could never rescue a
	# rejected password, only announce "Face Verified." before sudo refused. pam-config reads
	# its state back from this file, so dropping the line is what disables it.
	if [ -f /etc/pam.d/common-auth-pc ] && grep -q 'pam_gaze\.so[[:space:]]\{1,\}retry' /etc/pam.d/common-auth-pc; then
		sed -i '/pam_gaze\.so[[:space:]]\{1,\}retry/d' /etc/pam.d/common-auth-pc
	fi

	# Preserve an active mode on upgrades, otherwise enable sequential mode.
	# Query status is always zero, so detect the auth: output.
	if ! pam-config -q --gaze 2>/dev/null | grep -q '^auth:' &&
		! pam-config -q --gaze_grosshack 2>/dev/null | grep -q '^auth:'; then
		if ! pam_config_error="$(pam-config -a --gaze 2>&1)"; then
			printf '\n\033[1;33m[Gaze Notice]\033[0m Could not add Gaze to the common PAM stack:\n' >&2
			printf '%s\n' "$pam_config_error" | sed 's/^/  /' >&2
			printf 'sudo and polkit will not use face authentication until this succeeds.\n' >&2
			printf 'Run "sudo pam-config -a --gaze" and then "gaze doctor".\n\n' >&2
		fi
	fi
}

# Regenerate PAM files after a Gaze profile update, but only when Gaze is
# already selected. Never replace another active authselect profile.
apply_authselect_profile() {
	command -v authselect >/dev/null 2>&1 || return 0
	authselect current --raw 2>/dev/null | grep -q '^gaze\([[:space:]]\|$\)' || return 0

	# authselect runs `dconf update`, which makes every open GNOME session reload all its
	# settings and can crash the shell. Hide dconf from it and compile the database quietly.
	if unshare -m true >/dev/null 2>&1; then
		unshare -m sh -c 'mount --bind /usr/bin/true /usr/bin/dconf; authselect apply-changes' >/dev/null 2>&1 || true
		if [ -d /etc/dconf/db/distro.d ] && command -v dconf >/dev/null 2>&1; then
			dconf compile /etc/dconf/db/distro /etc/dconf/db/distro.d >/dev/null 2>&1 || true
		fi
	else
		authselect apply-changes >/dev/null 2>&1 || true
	fi
}

apply_authselect_profile

if is_suse; then
	configure_pam_suse
fi

# SELinux blocks the display-manager greeter (xdm_t) from accessing the camera by
# default. The denial is silent and can look like a camera failure, so load the
# policy here; the base package owns it regardless of which desktop is installed.
if [ -f /usr/share/gaze/gaze-gdm-camera.pp ] && command -v semodule >/dev/null 2>&1; then
	if ! semodule -i /usr/share/gaze/gaze-gdm-camera.pp >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
		echo "gaze: failed to load the gaze-gdm-camera SELinux policy;" >&2
		echo "gaze: face authentication at the GDM login screen will not work until you run" >&2
		echo "gaze:   sudo semodule -i /usr/share/gaze/gaze-gdm-camera.pp" >&2
	fi
fi

# The keyring policy lets xdm_t access /etc/shadow and the TPM. `gaze keyring`
# loads it when a credential is enrolled; upgrades refresh it only if already loaded.
if [ -f /usr/share/gaze/gaze-greeter-keyring.pp ] && command -v semodule >/dev/null 2>&1 \
	&& semodule -l 2>/dev/null | grep -Eq '^gaze-greeter-keyring([[:space:]]|$)'; then
	semodule -i /usr/share/gaze/gaze-greeter-keyring.pp >/dev/null 2>&1 || true
fi

if [ -d /run/systemd/system ]; then
	systemctl daemon-reload >/dev/null 2>&1 || true
	dbus-send --system --type=method_call --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.ReloadConfig >/dev/null 2>&1 || true
	if ! cpu_lacks_avx2; then
		systemctl --no-block try-restart gazed >/dev/null 2>&1 || true
	fi
elif [ "$(cat /proc/1/comm 2>/dev/null)" = dinit ]; then
	dbus-send --system --type=method_call --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.ReloadConfig >/dev/null 2>&1 || true
	if ! cpu_lacks_avx2; then
		dinitctl --system restart --no-wait --ignore-unstarted gazed >/dev/null 2>&1 || true
	fi
fi
