// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2

SettingRow {
    id: row

    required property string pamState
    property string explanation
    signal changeRequested(bool enabled)

    hint: pamState === "manual" ? i18n("Set up by hand in /etc/pam.d, so change it there") : explanation

    QQC2.Switch {
        enabled: kcm.settings.unlocked && !kcm.pam.busy && (row.pamState === "on" || row.pamState === "off")
        checked: row.pamState === "on" || row.pamState === "manual"
        onToggled: {
            row.changeRequested(checked);
            checked = Qt.binding(() => row.pamState === "on" || row.pamState === "manual");
        }
    }
}
