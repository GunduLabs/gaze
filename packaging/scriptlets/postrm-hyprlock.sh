#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -e

case "${1:-}" in
1 | 2 | upgrade | failed-upgrade | abort-upgrade | abort-install) exit 0 ;;
esac

cat <<'EOF'

Gaze hyprlock PAM service removed.
If your hyprlock.conf still references module = hyprlock-gaze, hyprlock
will fall back to its default PAM service. Update hyprlock.conf to remove
the reference.
EOF
