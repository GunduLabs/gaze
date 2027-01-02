#!/bin/sh
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

set -e

flag=/etc/gaze/pam-arch.configured
if [ -f "$flag" ]; then
    while IFS= read -r f; do
        [ -f "$f" ] || continue
        if grep -qxF "$f" /etc/gaze/pam-arch.faillock-kept 2>/dev/null; then
            sed -i '/pam_gaze/d' "$f" || true
        else
            sed -i '/pam_gaze/d; /^-auth       requisite     pam_faillock\.so preauth$/d' "$f" || true
        fi
    done < "$flag"
    rm -f "$flag" || true
fi

sed -i '/pam_gaze/d' /etc/pam.d/sudo 2>/dev/null || true

created_pam_file_is_unedited() {
    rest=$(sed '/pam_gaze/d; /^-auth       requisite     pam_faillock\.so preauth$/d; /^#%PAM-1\.0$/d; /^[[:space:]]*$/d' "$1" | awk '{ $1 = $1; print }')
    [ "$rest" = "$(printf '%s include system-auth\n' auth account password session)" ]
}

flag=/etc/gaze/pam-arch.polkit-configured
if [ -f "$flag" ]; then
    while IFS= read -r f; do
        [ -f "$f" ] || continue
        if created_pam_file_is_unedited "$f"; then
            rm -f "$f" || true
        else
            sed -i '/pam_gaze/d; /^-auth       requisite     pam_faillock\.so preauth$/d' "$f" || true
            printf 'Kept your edited %s and removed only the Gaze lines.\n' "$f" >&2
        fi
    done < "$flag"
    rm -f "$flag" || true
fi

rm -f /etc/gaze/polkit-1.pam.bak || true
rm -f /etc/gaze/pam-sudo.optout || true
rm -f /etc/gaze/pam-arch.faillock-kept || true
