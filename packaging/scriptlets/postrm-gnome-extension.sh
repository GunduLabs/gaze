#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -e

case "${1:-}" in
    1|2|upgrade|failed-upgrade|abort-install|abort-upgrade) exit 0 ;;
    *) rm -f /etc/dconf/db/gdm.d/99-gaze* 2>/dev/null || true ;;
esac

if [ -d /run/systemd/system ]; then
    if [ -d /etc/dconf/db/gdm.d ]; then
        dconf compile /etc/dconf/db/gdm /etc/dconf/db/gdm.d >/dev/null 2>&1 || true
    fi
    glib-compile-schemas /usr/share/glib-2.0/schemas >/dev/null 2>&1 || true
fi
