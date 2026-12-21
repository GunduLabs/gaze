#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -eu

for os_rel in /etc/os-release /usr/lib/os-release; do
	[ -r "$os_rel" ] || continue
	# shellcheck disable=SC1090
	. "$os_rel"
	case "${ID:-} ${ID_LIKE:-}" in
	*opensuse* | *suse*) exit 0 ;;
	*) exit 1 ;;
	esac
done
exit 1
