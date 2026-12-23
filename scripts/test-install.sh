#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs the installer and package scriptlets against a private directory with a stub authselect.
set -euo pipefail
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{bin,etc/gaze,etc/pam.d,etc/authselect,usr/bin}

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

expect() {
    [ "$2" = "$3" ] || fail "$1: expected '$2', got '$3'"
}

relocate() {
    sed -e "s#/etc/#$root/etc/#g" -e "s#/usr/bin/gaze-kde-pam#$root/usr/bin/gaze-kde-pam#g" "$1"
}

cat >"$root/bin/authselect" <<'STUB'
#!/bin/sh
state="$STUB_ROOT/selected"
case "$1" in
current) cat "$state" ;;
check) [ ! -e "$STUB_ROOT/edited" ] ;;
show) grep -qx "$2" "$STUB_ROOT/profiles" ;;
list) sed 's/^/- /; s/$/ description/' "$STUB_ROOT/profiles" ;;
select)
    [ ! -e "$STUB_ROOT/refuse" ] || exit 1
    case "$*" in *unsupported*) exit 1 ;; esac
    shift
    echo "$*" >"$state"
    ;;
enable-feature)
    case "$2" in unsupported*) exit 1 ;; esac
    echo "$(cat "$state") $2" >"$state"
    ;;
esac
STUB
chmod +x "$root/bin/authselect"
echo 'ID=fedora' >"$root/etc/os-release"
relocate "$repo/packaging/scriptlets/prerm-rpm.sh" >"$root/prerm.sh"
previous="$root/etc/gaze/authselect.previous"

# remove_rpm <scriptlet argument> <selected profile> <recorded profile> [recorded feature...]
remove_rpm() {
    local arg=$1 selected=$2 recorded=$3
    shift 3
    echo "$selected" >"$root/selected"
    printf 'local\nminimal\nsssd\ngaze\ncustom/site\n' >"$root/profiles"
    rm -f "$previous"
    if [ -n "$recorded" ]; then
        { printf 'Profile ID: %s\nEnabled features:\n' "$recorded"; [ $# -eq 0 ] || printf -- '- %s\n' "$@"; } >"$previous"
    fi
    PATH="$root/bin:$PATH" STUB_ROOT="$root" sh "$root/prerm.sh" "$arg" 2>"$root/stderr" || fail "scriptlet blocks removal"
}

remove_rpm 0 'gaze with-silent-lastlog' local with-fingerprint with-mkhomedir
expect 'previous profile' 'local with-fingerprint with-mkhomedir' "$(cat "$root/selected")"
[ ! -e "$previous" ] || fail 'a restored record would be reused by the next install'
remove_rpm 1 'gaze with-silent-lastlog' local
expect 'upgrade' 'gaze with-silent-lastlog' "$(cat "$root/selected")"
[ -e "$previous" ] || fail 'an upgrade dropped the previous profile'
for selected in 'sssd with-sudo' 'custom/site with-faillock' 'custom/gaze-site'; do
    remove_rpm 0 "$selected" local
    expect 'another profile' "$selected" "$(cat "$root/selected")"
done
mkdir -p "$root/etc/authselect/custom/gaze"
remove_rpm 0 'custom/gaze' local
expect 'existing custom/gaze' 'custom/gaze' "$(cat "$root/selected")"
rm -rf "$root/etc/authselect/custom"
remove_rpm 0 'custom/gaze' minimal
expect 'missing custom/gaze' 'minimal' "$(cat "$root/selected")"
remove_rpm 0 'gaze with-face-retry with-pamaccess with-silent-lastlog' ''
expect 'no record' 'local with-pamaccess with-silent-lastlog' "$(cat "$root/selected")"
remove_rpm 0 'gaze with-faillock' custom/deleted with-other
expect 'recorded profile is gone' 'local with-faillock' "$(cat "$root/selected")"
remove_rpm 0 gaze local with-faillock unsupported with-mkhomedir
expect 'unsupported feature' 'local with-faillock with-mkhomedir' "$(cat "$root/selected")"
touch "$root/edited"
remove_rpm 0 gaze local with-faillock
expect 'hand-edited PAM files' 'gaze' "$(cat "$root/selected")"
rm "$root/edited"
touch "$root/refuse"
remove_rpm 0 gaze local with-faillock
grep -q 'authselect select local with-faillock --force' "$root/stderr" || fail 'no repair command after a refusal'
[ -e "$previous" ] || fail 'a refusal dropped the previous profile'
echo 'PASS: RPM removal restores the previous authselect profile.'

relocate "$repo/packaging/scriptlets/postinst-kde.sh" >"$root/postinst-kde.sh"
printf '#!/bin/sh\necho "helper ran"\n' >"$root/usr/bin/gaze-kde-pam"
chmod +x "$root/usr/bin/gaze-kde-pam"
sh "$root/postinst-kde.sh" | grep -q 'is enabled' || fail 'KDE install does not report face unlock'
touch "$root/etc/gaze/lock-disabled"
expect 'KDE upgrade after disable' 'helper ran' "$(sh "$root/postinst-kde.sh")"
echo 'PASS: a KDE upgrade does not claim disabled face unlock is on.'

# installer_function <name>
installer_function() {
    relocate "$repo/docs/public/install.sh" | sed -n "/^$1() {/,/^}/p"
}

{
    printf 'NO_PAM=0\nproblem() { echo "$*"; }\nis_dinit() { return 1; }\nwait_for_daemon() { :; }\n'
    installer_function verify_install
    echo verify_install
} >"$root/verify.sh"
mkdir -p "$root/etc/authselect"
echo 'auth sufficient pam_unix.so' >"$root/etc/authselect/system-auth"
ln -s ../authselect/system-auth "$root/etc/pam.d/system-auth"
sh "$root/verify.sh" | grep -q 'No PAM service' || fail 'an unwired PAM stack is not reported'
echo 'auth sufficient pam_gaze.so' >"$root/etc/authselect/system-auth"
expect 'symlinked PAM stack' '' "$(sh "$root/verify.sh")"
echo 'PASS: the installer finds Gaze in symlinked PAM stacks.'

if command -v setsid >/dev/null 2>&1; then
    {
        printf 'set -eu\nAUTO_YES=0 BOLD= RESET= RED=\n'
        sed -n '/^fail() {/p' "$repo/docs/public/install.sh"
        for name in die prompt_continue; do installer_function "$name"; done
        echo prompt_continue
    } >"$root/prompt.sh"
    if setsid -w sh "$root/prompt.sh" </dev/null >"$root/prompt.log" 2>&1; then
        fail 'the installer continues without a terminal or --yes'
    fi
    grep -q -- '--yes' "$root/prompt.log" || fail "no --yes hint without a terminal: $(cat "$root/prompt.log")"
    if grep -q 'cannot open' "$root/prompt.log"; then fail 'raw shell error without a terminal'; fi
    echo 'PASS: the installer suggests --yes without a terminal.'
else
    echo 'SKIP: the no-terminal test requires setsid.'
fi
