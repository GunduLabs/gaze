// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <QStringList>
#include <functional>

class QProcess;

class KdePam : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool available READ available CONSTANT)
    Q_PROPERTY(bool busy READ busy NOTIFY changed)
    // on, off, manual (a pam_gaze line gaze-kde-pam does not own) or none (no such PAM service).
    Q_PROPERTY(QString lockScreen READ lockScreen NOTIFY changed)
    Q_PROPERTY(QString login READ login NOTIFY changed)
    Q_PROPERTY(QString error READ error NOTIFY changed)

public:
    explicit KdePam(QObject *parent = nullptr);

    bool available() const;
    bool busy() const { return m_busy; }
    QString lockScreen() const { return m_lockScreen; }
    QString login() const { return m_login; }
    QString error() const { return m_error; }

    Q_INVOKABLE void refresh();
    Q_INVOKABLE void setLockScreen(bool enabled);
    Q_INVOKABLE void setLogin(bool enabled);

Q_SIGNALS:
    void changed();

private:
    void run(const QString &program, const QStringList &arguments, std::function<void(int, QProcess &)> done);
    void change(const QStringList &arguments);

    bool m_busy = false;
    QString m_lockScreen;
    QString m_login;
    QString m_error;
};
