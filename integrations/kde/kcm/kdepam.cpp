// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

#include "kdepam.h"

#include <KLocalizedString>
#include <QFileInfo>
#include <QProcess>

namespace
{
// pkexec matches the polkit action on this exact path.
const QString Helper = QStringLiteral("/usr/bin/gaze-kde-pam");
constexpr int NotStarted = -1;
constexpr int PromptDismissed = 126;
}

KdePam::KdePam(QObject *parent)
    : QObject(parent)
{
}

bool KdePam::available() const
{
    return QFileInfo(Helper).isExecutable();
}

void KdePam::run(const QString &program, const QStringList &arguments, std::function<void(int, QProcess &)> done)
{
    auto *process = new QProcess(this);
    connect(process, &QProcess::finished, this, [process, done](int code, QProcess::ExitStatus status) {
        process->deleteLater();
        done(status == QProcess::NormalExit ? code : 1, *process);
    });
    connect(process, &QProcess::errorOccurred, this, [process, done](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart) {
            process->deleteLater();
            done(NotStarted, *process);
        }
    });
    process->start(program, arguments);
}

void KdePam::refresh()
{
    if (!available()) {
        return;
    }
    run(Helper, {QStringLiteral("query")}, [this](int code, QProcess &process) {
        m_busy = false;
        if (code == 0) {
            const QStringList lines = QString::fromUtf8(process.readAllStandardOutput()).split(QLatin1Char('\n'));
            for (const QString &line : lines) {
                const QString value = line.section(QLatin1Char('='), 1);
                if (line.startsWith(QLatin1String("lock-screen="))) {
                    m_lockScreen = value;
                } else if (line.startsWith(QLatin1String("login="))) {
                    m_login = value;
                }
            }
        }
        Q_EMIT changed();
    });
}

void KdePam::change(const QStringList &arguments)
{
    if (m_busy) {
        return;
    }
    m_busy = true;
    m_error.clear();
    Q_EMIT changed();
    run(QStringLiteral("pkexec"), QStringList{Helper} + arguments, [this](int code, QProcess &process) {
        if (code == NotStarted) {
            m_error = i18n("Install pkexec to change this setting here");
        } else if (code != 0 && code != PromptDismissed) {
            m_error = i18n("Could not change face authentication: %1", QString::fromUtf8(process.readAllStandardError()).trimmed());
        }
        refresh();
    });
}

void KdePam::setLockScreen(bool enabled)
{
    change(enabled ? QStringList{QStringLiteral("enable"), QStringLiteral("--force")} : QStringList{QStringLiteral("disable")});
}

void KdePam::setLogin(bool enabled)
{
    change({enabled ? QStringLiteral("enable-login") : QStringLiteral("disable-login")});
}
