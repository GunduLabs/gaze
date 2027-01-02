// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

#include "gazekcm.h"

#include <KLocalizedString>
#include <KPluginFactory>
#include <QDBusArgument>
#include <QDBusConnection>
#include <QDBusServiceWatcher>
#include <QDir>
#include <QFile>
#include <algorithm>

#include <fcntl.h>
#include <linux/videodev2.h>
#include <pwd.h>
#include <sys/ioctl.h>
#include <unistd.h>

K_PLUGIN_CLASS_WITH_JSON(GazeKcm, "kcm_gaze.json")

namespace
{
// Used when the daemon predates VerifyTimeoutMs.
constexpr int DefaultTestTimeoutMs = 20000;
constexpr int TestResultMs = 4000;

QString enrollPrompt(const QString &id)
{
    if (id == QLatin1String("look-straight")) return i18n("Face the camera");
    if (id == QLatin1String("look-up")) return i18n("Tilt your face slightly up");
    if (id == QLatin1String("look-down")) return i18n("Tilt your face slightly down");
    if (id == QLatin1String("look-left")) return i18n("Turn your face slightly left");
    if (id == QLatin1String("look-right")) return i18n("Turn your face slightly right");
    if (id == QLatin1String("captured")) return i18n("Captured");
    if (id == QLatin1String("completed")) return i18n("Enrollment complete");
    if (id == QLatin1String("cancelled")) return i18n("Enrollment cancelled");
    if (id == QLatin1String("db-failed")) return i18n("Database error during enrollment");
    if (id == QLatin1String("camera-failed")) return i18n("Camera error during enrollment");
    return id;
}

QString hintText(const QString &id)
{
    if (id == QLatin1String("no-face")) return i18n("Please look at the camera...");
    if (id == QLatin1String("too-dark")) return i18n("Need more light...");
    if (id == QLatin1String("clipped")) return i18n("Face is clipped. Please move back...");
    if (id == QLatin1String("not-centered")) return i18n("Please center your face...");
    if (id == QLatin1String("too-far")) return i18n("Please come closer...");
    if (id == QLatin1String("too-close")) return i18n("Please back up...");
    if (id == QLatin1String("ready") || id == QLatin1String("usable")) return i18n("Hold still...");
    return {};
}

QString testFailureText(const QString &rgb, const QString &ir)
{
    const auto seen = [](const QString &status) {
        return status == QLatin1String("ready") || status == QLatin1String("usable");
    };
    const auto idle = [](const QString &status) {
        return status == QLatin1String("unused") || status == QLatin1String("no-face");
    };
    if (rgb == QLatin1String("unused") && ir == QLatin1String("unused")) return i18n("Face authentication could not run");
    if (seen(rgb) || seen(ir)) return i18n("Face not recognized");
    if (rgb == QLatin1String("too-dark") || ir == QLatin1String("too-dark")) return i18n("Too dark for face authentication");
    if (idle(rgb) && idle(ir)) return i18n("No face detected");
    return i18n("Move your face into the frame and try again");
}

enum class CameraKind { Color, Infrared, Unknown };

bool isMonoFormat(quint32 pixelformat)
{
    static const QList<QByteArray> mono{"GREY", "Y04 ", "Y06 ", "Y10 ", "Y12 ", "Y14 ", "Y16 ", "Y10B", "Y10P", "Y12P", "Y14P", "Y8I ", "Y12I", "Y16I"};
    const quint32 fourcc = pixelformat & ~(1U << 31);
    const char code[] = {char(fourcc & 0xff), char((fourcc >> 8) & 0xff), char((fourcc >> 16) & 0xff), char((fourcc >> 24) & 0xff)};
    return mono.contains(QByteArray(code, sizeof(code)));
}

bool streamsIrAsNv12(const QString &device)
{
    static const QList<QByteArray> cameras{"usb:v413cpc015"};
    QFile modalias(QStringLiteral("/sys/class/video4linux/%1/device/modalias").arg(device.section(QLatin1Char('/'), -1)));
    if (!modalias.open(QIODevice::ReadOnly)) {
        return false;
    }
    const QByteArray value = modalias.readAll().trimmed().toLower();
    return std::any_of(cameras.cbegin(), cameras.cend(), [&](const QByteArray &camera) {
        return value.startsWith(camera);
    });
}

CameraKind cameraKind(const QString &device)
{
    const int fd = ::open(QFile::encodeName(device).constData(), O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) {
        return CameraKind::Unknown;
    }
    v4l2_fmtdesc format{};
    format.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    bool sawFormat = false;
    bool color = false;
    bool onlyNv12 = true;
    for (; ::ioctl(fd, VIDIOC_ENUM_FMT, &format) == 0; ++format.index) {
        sawFormat = true;
        onlyNv12 = onlyNv12 && format.pixelformat == V4L2_PIX_FMT_NV12;
        if (!isMonoFormat(format.pixelformat)) {
            color = true;
        }
    }
    ::close(fd);
    if (sawFormat && onlyNv12 && streamsIrAsNv12(device)) {
        return CameraKind::Infrared;
    }
    return sawFormat && !color ? CameraKind::Infrared : CameraKind::Color;
}
}

GazeKcm::GazeKcm(QObject *parent, const KPluginMetaData &data)
    : KQuickConfigModule(parent, data)
{
    const passwd *entry = getpwuid(getuid());
    m_user = entry ? QString::fromLocal8Bit(entry->pw_name) : QString();
    setButtons(NoAdditionalButton);

    auto bus = QDBusConnection::systemBus();
    bus.connect(GazeBus::Service, GazeBus::Path, GazeBus::Service, QStringLiteral("EnrollStatus"), this, SLOT(onEnrollStatus(QDBusMessage)));
    bus.connect(GazeBus::Service, GazeBus::Path, GazeBus::Service, QStringLiteral("FaceStatus"), this, SLOT(onFaceStatus(QDBusMessage)));
    bus.connect(GazeBus::Service, GazeBus::Path, GazeBus::Service, QStringLiteral("PreviewFrame"), this, SLOT(onPreviewFrame(QDBusMessage)));
    bus.connect(GazeBus::Service, GazeBus::Path, GazeBus::Service, QStringLiteral("VerifyStatus"), this, SLOT(onVerifyStatus(QDBusMessage)));
    bus.connect(GazeBus::Service, GazeBus::Path, GazeBus::Service, QStringLiteral("VerifyDiagnostic"), this, SLOT(onVerifyDiagnostic(QDBusMessage)));

    m_testTimeout.setSingleShot(true);
    connect(&m_testTimeout, &QTimer::timeout, this, [this] {
        if (m_testState != QLatin1String("running")) {
            return;
        }
        call(QStringLiteral("VerifyStop"), {});
        finishTest(QStringLiteral("timeout"));
    });

    // The verdict is a notice, not state, so it clears itself.
    m_testReset.setSingleShot(true);
    m_testReset.setInterval(TestResultMs);
    connect(&m_testReset, &QTimer::timeout, this, [this] {
        m_testState = QStringLiteral("idle");
        Q_EMIT testChanged();
    });

    auto *watcher = new QDBusServiceWatcher(QString(GazeBus::Service), bus, QDBusServiceWatcher::WatchForRegistration | QDBusServiceWatcher::WatchForUnregistration, this);
    connect(watcher, &QDBusServiceWatcher::serviceUnregistered, this, &GazeKcm::serviceLost);
    connect(watcher, &QDBusServiceWatcher::serviceRegistered, this, [this] {
        refresh();
        m_settings.load();
    });

    refresh();
    m_settings.load();
}

GazeKcm::~GazeKcm()
{
    if (m_enrollState == QLatin1String("running")) {
        GazeBus::sendGaze(QStringLiteral("EnrollStop"));
    } else if (m_testState == QLatin1String("running")) {
        GazeBus::sendGaze(QStringLiteral("VerifyStop"));
    } else {
        return;
    }
    GazeBus::sendGaze(QStringLiteral("Release"));
}

void GazeKcm::setError(const QString &error)
{
    if (m_error != error) {
        m_error = error;
        Q_EMIT errorChanged();
    }
}

void GazeKcm::call(const QString &method, const QVariantList &args, GazeBus::Reply done)
{
    GazeBus::callGaze(this, method, args, std::move(done));
}

void GazeKcm::refresh(bool keepError)
{
    call(QStringLiteral("ListFaces"), {m_user}, [this, keepError](const QDBusMessage &reply) {
        if (reply.type() == QDBusMessage::ErrorMessage) {
            // A user without a profile yet is an empty list, not a failure.
            const bool noProfile = reply.errorName() == QLatin1String("org.freedesktop.DBus.Error.FileNotFound");
            m_faces.setFaces({});
            setError(noProfile ? QString() : GazeBus::errorText(reply));
            return;
        }
        QList<Face> faces;
        const QDBusArgument list = reply.arguments().value(0).value<QDBusArgument>();
        list.beginArray();
        while (!list.atEnd()) {
            Face face;
            list.beginStructure();
            list >> face.name >> face.samples >> face.rgb >> face.ir;
            list.endStructure();
            faces.append(face);
        }
        list.endArray();
        m_faces.setFaces(std::move(faces));
        if (!keepError) {
            setError(QString());
        }
    });
}

void GazeKcm::callFaceMethod(const QString &method, const QVariantList &args)
{
    call(method, args, [this](const QDBusMessage &reply) {
        const bool failed = reply.type() == QDBusMessage::ErrorMessage;
        setError(failed ? GazeBus::errorText(reply) : QString());
        refresh(failed);
    });
}

void GazeKcm::renameFace(const QString &oldName, const QString &newName)
{
    callFaceMethod(QStringLiteral("RenameFace"), {m_user, oldName, newName});
}

void GazeKcm::deleteFace(const QString &name)
{
    callFaceMethod(QStringLiteral("DeleteFace"), {m_user, name});
}

bool GazeKcm::hasFace(const QString &name) const
{
    return m_faces.contains(name);
}

QString GazeKcm::suggestedName() const
{
    const QString base = QStringLiteral("default");
    if (!m_faces.contains(base)) {
        return base;
    }
    for (int n = 2;; ++n) {
        const QString name = QStringLiteral("face-%1").arg(n);
        if (!m_faces.contains(name)) {
            return name;
        }
    }
}

bool GazeKcm::busy() const
{
    return m_enrollState == QLatin1String("running") || m_testState == QLatin1String("running");
}

void GazeKcm::claimAnd(const QString &method, const QVariantList &args, std::function<bool()> active, std::function<void(const QString &)> failed, std::function<void()> started)
{
    call(QStringLiteral("Claim"), {m_user}, [this, method, args, active, failed, started](const QDBusMessage &claim) {
        if (claim.type() == QDBusMessage::ErrorMessage) {
            failed(GazeBus::errorText(claim));
            return;
        }
        if (!active()) {
            if (!busy()) {
                release();
            }
            return;
        }
        call(method, args, [failed, started](const QDBusMessage &start) {
            if (start.type() == QDBusMessage::ErrorMessage) {
                failed(GazeBus::errorText(start));
            } else if (started) {
                started();
            }
        });
    });
}

void GazeKcm::release()
{
    call(QStringLiteral("Release"), {});
}

void GazeKcm::finishEnroll(const QString &state, const QString &prompt)
{
    m_enrollState = state;
    m_prompt = prompt;
    m_faceHint.clear();
    Q_EMIT enrollChanged();
    release();
    refresh();
}

void GazeKcm::serviceLost()
{
    const QString lost = i18n("Lost contact with the Gaze daemon");
    if (m_enrollState == QLatin1String("running")) {
        finishEnroll(QStringLiteral("failed"), lost);
    } else if (m_testState == QLatin1String("running")) {
        finishTest(QStringLiteral("failed"), lost);
    }
}

void GazeKcm::startEnroll(const QString &name)
{
    if (busy()) {
        return;
    }
    m_enrollState = QStringLiteral("running");
    m_prompt = i18n("Starting enrollment…");
    m_faceHint.clear();
    m_progress = 0;
    m_steps = 0;
    m_preview.clear();
    Q_EMIT enrollChanged();
    Q_EMIT previewChanged();

    const quint64 attempt = ++m_enrollAttempt;
    const auto active = [this, attempt] {
        return m_enrollAttempt == attempt && m_enrollState == QLatin1String("running");
    };
    call(QStringLiteral("AuthorizeEnrollment"), {}, [this, name, active](const QDBusMessage &reply) {
        if (!active()) {
            return;
        }
        if (reply.type() == QDBusMessage::ErrorMessage) {
            finishEnroll(QStringLiteral("failed"), GazeBus::errorText(reply));
            return;
        }
        claimAnd(QStringLiteral("EnrollStart"), {name}, active, [this, active](const QString &error) {
            if (active()) {
                finishEnroll(QStringLiteral("failed"), error);
            }
        });
    });
}

void GazeKcm::stopEnroll()
{
    if (m_enrollState == QLatin1String("running")) {
        call(QStringLiteral("EnrollStop"), {});
        finishEnroll(QStringLiteral("idle"), QString());
    } else {
        m_enrollState = QStringLiteral("idle");
        Q_EMIT enrollChanged();
    }
    m_preview.clear();
    Q_EMIT previewChanged();
}

void GazeKcm::onEnrollStatus(const QDBusMessage &message)
{
    if (m_enrollState != QLatin1String("running")) {
        return;
    }
    const QVariantList args = message.arguments();
    if (args.size() < 6) {
        return;
    }
    m_progress = args.at(1).toUInt();
    m_steps = args.at(2).toUInt();
    const bool done = args.at(3).toBool();
    const QString id = args.at(4).toString();
    if (id == QLatin1String("db-failed") || id == QLatin1String("camera-failed") || id == QLatin1String("cancelled")) {
        finishEnroll(QStringLiteral("failed"), enrollPrompt(id));
    } else if (done) {
        const bool saved = id == QLatin1String("completed");
        finishEnroll(saved ? QStringLiteral("done") : QStringLiteral("failed"), saved ? enrollPrompt(id) : i18n("Enrollment finished without saving."));
    } else {
        const double remaining = args.at(5).toDouble();
        m_prompt = remaining > 0 ? i18n("%1 [%2s]", enrollPrompt(id), QString::number(remaining, 'f', 1)) : enrollPrompt(id);
        Q_EMIT enrollChanged();
    }
}

void GazeKcm::onFaceStatus(const QDBusMessage &message)
{
    if (m_enrollState != QLatin1String("running") || message.arguments().isEmpty()) {
        return;
    }
    m_faceHint = hintText(message.arguments().at(0).toString());
    Q_EMIT enrollChanged();
}

void GazeKcm::onPreviewFrame(const QDBusMessage &message)
{
    if (m_enrollState != QLatin1String("running") || message.arguments().isEmpty()) {
        return;
    }
    m_preview = QStringLiteral("data:image/jpeg;base64,") + QString::fromLatin1(message.arguments().at(0).toByteArray().toBase64());
    Q_EMIT previewChanged();
}

void GazeKcm::finishTest(const QString &state, const QString &message)
{
    m_testTimeout.stop();
    m_testState = state;
    m_testMessage = message;
    m_testReset.start();
    Q_EMIT testChanged();
    release();
}

void GazeKcm::testFace()
{
    if (busy()) {
        return;
    }
    m_testReset.stop();
    m_testMessage.clear();
    m_testDiagnostic.clear();
    m_testState = QStringLiteral("running");
    Q_EMIT testChanged();
    call(QStringLiteral("VerifyTimeoutMs"), {}, [this](const QDBusMessage &reply) {
        if (m_testState != QLatin1String("running")) {
            return;
        }
        const bool known = reply.type() != QDBusMessage::ErrorMessage;
        m_testTimeout.setInterval(known ? int(reply.arguments().value(0).toUInt()) : DefaultTestTimeoutMs);
        startTest();
    });
}

void GazeKcm::startTest()
{
    claimAnd(
        QStringLiteral("VerifyStart"), {QStringLiteral("any")},
        [this] {
            return m_testState == QLatin1String("running");
        },
        [this](const QString &error) {
            if (m_testState != QLatin1String("running")) {
                return;
            }
            setError(error);
            finishTest(QStringLiteral("failed"));
        },
        [this] {
            if (m_testState == QLatin1String("running")) {
                m_testTimeout.start();
            }
        });
}

void GazeKcm::onVerifyStatus(const QDBusMessage &message)
{
    if (m_testState != QLatin1String("running") || message.arguments().isEmpty()) {
        return;
    }
    const QVariantList args = message.arguments();
    if (args.at(0).toString() == QLatin1String("verify-match")) {
        finishTest(QStringLiteral("success"));
        return;
    }
    const QString rgb = args.value(2).toString();
    const QString ir = args.value(3).toString();
    const bool refused = rgb == QLatin1String("unused") && ir == QLatin1String("unused");
    finishTest(QStringLiteral("failed"), refused && !m_testDiagnostic.isEmpty() ? m_testDiagnostic : testFailureText(rgb, ir));
}

void GazeKcm::onVerifyDiagnostic(const QDBusMessage &message)
{
    if (m_testState != QLatin1String("running") || message.arguments().isEmpty()) {
        return;
    }
    m_testDiagnostic = message.arguments().at(0).toString();
}

QVariantList GazeKcm::cameraSources(bool infrared) const
{
    struct Camera {
        QString label;
        QString device;
        CameraKind kind;
    };
    QList<Camera> cameras;
    const QDir sysfs(QStringLiteral("/sys/class/video4linux"));
    for (const QString &node : sysfs.entryList({QStringLiteral("video*")}, QDir::Dirs | QDir::NoDotAndDotDot, QDir::Name | QDir::LocaleAware)) {
        // Each camera exposes metadata nodes next to its capture node. Only capture nodes have index 0.
        QFile index(sysfs.filePath(node + QStringLiteral("/index")));
        if (index.open(QIODevice::ReadOnly) && index.readAll().trimmed() != "0") {
            continue;
        }
        QFile name(sysfs.filePath(node + QStringLiteral("/name")));
        const QString device = QStringLiteral("/dev/") + node;
        const QString label = name.open(QIODevice::ReadOnly) ? QString::fromLocal8Bit(name.readAll().trimmed()) : QString();
        cameras.append({label.isEmpty() ? device : label, device, cameraKind(device)});
    }

    const bool anyInfrared = std::any_of(cameras.cbegin(), cameras.cend(), [](const Camera &camera) {
        return camera.kind == CameraKind::Infrared;
    });
    const auto offered = [&](const Camera &camera) {
        if (camera.kind == CameraKind::Unknown) return true;
        if (!infrared) return camera.kind == CameraKind::Color;
        return anyInfrared ? camera.kind == CameraKind::Infrared : cameras.size() > 1;
    };

    QVariantList sources;
    for (const Camera &camera : std::as_const(cameras)) {
        if (!offered(camera)) {
            continue;
        }
        const bool shared = std::count_if(cameras.cbegin(), cameras.cend(), [&](const Camera &other) {
                                return other.label == camera.label;
                            })
            > 1;
        const QString text = shared && camera.label != camera.device ? QStringLiteral("%1 (%2)").arg(camera.label, camera.device) : camera.label;
        sources.append(QVariantMap{{QStringLiteral("text"), text}, {QStringLiteral("value"), camera.device}});
    }
    return sources;
}

#include "gazekcm.moc"
