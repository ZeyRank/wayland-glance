#include <kwin/activities.h>
#include <kwin/core/inputdevice.h>
#include <kwin/core/output.h>
#include <kwin/core/rendertarget.h>
#include <kwin/core/renderviewport.h>
#include <kwin/effect/effect.h>
#include <kwin/effect/effecthandler.h>
#include <kwin/input.h>
#include <kwin/input_event.h>
#include <kwin/input_event_spy.h>
#include <kwin/opengl/glshader.h>
#include <kwin/opengl/glshadermanager.h>
#include <kwin/opengl/glvertexbuffer.h>
#include <kwin/pointer_input.h>
#include <kwin/virtualdesktops.h>
#include <kwin/wayland/seat.h>
#include <kwin/wayland_server.h>
#include <kwin/window.h>
#include <kwin/workspace.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <optional>
#include <numeric>
#include <KGlobalAccel>
#include <QAction>
#include <QDBusConnection>
#include <QDBusConnectionInterface>
#include <QDBusContext>
#include <QDBusMessage>
#include <QElapsedTimer>
#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QPointer>
#include <QTimer>

using namespace KWin;

namespace
{
constexpr auto service = "org.zeyrank.WaylandGlance.KWin";
constexpr auto app = "org.zeyrank.WaylandGlance";
constexpr auto path = "/org/zeyrank/WaylandGlance";

class GlanceEffect : public Effect, protected QDBusContext, private InputEventSpy
{
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.zeyrank.WaylandGlance.KWin")

public:
    GlanceEffect()
    {
        m_motion.start();
        m_correctionTimer.setSingleShot(true);
        m_correctionTimer.setTimerType(Qt::PreciseTimer);
        connect(&m_correctionTimer, &QTimer::timeout, this, [] {
            effects->addRepaintFull();
        });
        connect(effects, &EffectsHandler::screenAboutToLock, this, &GlanceEffect::hideCorrection);
        connect(input(), &InputRedirection::globalPointerChanged, this, [this](const QPointF &pos) {
            remember(pos);
        });
        input()->installInputEventSpy(this);
        remember(input()->globalPointer());
        noteActivation(workspace()->activeWindow());
        connect(workspace(), &Workspace::windowActivated, this, [this](Window *window) {
            noteActivation(window);
        });

        auto bus = QDBusConnection::sessionBus();
        if (!bus.registerObject(path, this, QDBusConnection::ExportScriptableSlots)) {
            qWarning("Wayland Glance: cannot register KWin D-Bus object");
        } else if (!(m_registered = bus.registerService(service))) {
            bus.unregisterObject(path);
            qWarning("Wayland Glance: cannot register KWin D-Bus service");
        }

        const auto registerShortcut = [this](const QString &name, const QString &text,
                                             const QString &key, const char *method) {
            auto *shortcut = new QAction(text, this);
            shortcut->setObjectName(name);
            shortcut->setAutoRepeat(false);
            const QList<QKeySequence> keys{QKeySequence(key)};
            KGlobalAccel::self()->setDefaultShortcut(shortcut, keys);
            KGlobalAccel::self()->setShortcut(shortcut, keys);
            connect(shortcut, &QAction::triggered, this, [method] {
                const auto call = QDBusMessage::createMethodCall(app, path, app, method);
                QDBusConnection::sessionBus().call(call, QDBus::NoBlock);
            });
        };
        registerShortcut(QStringLiteral("WaylandGlanceToggle"), tr("Pause or resume Wayland Glance"),
                         QStringLiteral("Meta+Alt+G"), "Toggle");
        registerShortcut(QStringLiteral("WaylandGlanceCorrectMiss"), tr("Correct a Wayland Glance miss"),
                         QStringLiteral("Meta+Alt+M"), "BeginCorrection");
    }

    ~GlanceEffect() override
    {
        hideCorrection();
        if (m_registered) {
            auto bus = QDBusConnection::sessionBus();
            bus.unregisterService(service);
            bus.unregisterObject(path);
        }
    }

    bool isActive() const override
    {
        return m_correctionTimer.isActive();
    }

    bool blocksDirectScanout() const override
    {
        return isActive();
    }

    bool paintScreen(const RenderTarget &target, const RenderViewport &viewport, int mask,
                     const Region &deviceRegion, LogicalOutput *screen) override
    {
        if (!effects->paintScreen(target, viewport, mask, deviceRegion, screen)) {
            return false;
        }
        const Region damage = deviceRegion & viewport.deviceRect();
        if (!isActive() || !target.framebuffer() || damage.isEmpty()) {
            return true;
        }

        const auto bounds = viewport.renderRect();
        const auto scale = viewport.scale();
        const float left = bounds.left() * scale;
        const float right = bounds.right() * scale;
        const float top = bounds.top() * scale;
        const float bottom = bounds.bottom() * scale;
        const std::array vertices{
            QVector2D(left, top), QVector2D(right, top),
            QVector2D(left, bottom), QVector2D(right, bottom),
        };
        ShaderBinder shader(ShaderTrait::UniformColor | ShaderTrait::TransformColorspace);
        shader.shader()->setUniform(GLShader::Mat4Uniform::ModelViewProjectionMatrix, viewport.projectionMatrix());
        shader.shader()->setColorspaceUniforms(ColorDescription::sRGB, target.colorDescription(), RenderingIntent::Perceptual);
        shader.shader()->setUniform(GLShader::ColorUniform::Color, QColor(120, 120, 120, 128));

        auto *verticesBuffer = GLVertexBuffer::streamingBuffer();
        verticesBuffer->setVertices(vertices);
        glEnable(GL_BLEND);
        glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
        glEnable(GL_SCISSOR_TEST);
        verticesBuffer->render(damage, GL_TRIANGLE_STRIP, true);
        glDisable(GL_SCISSOR_TEST);
        glDisable(GL_BLEND);
        return true;
    }

public Q_SLOTS:
    Q_SCRIPTABLE void SetInputDelays(quint32 keyboardMs, quint32 mouseMs)
    {
        if (!calledByApp()) {
            sendErrorReply(QDBusError::AccessDenied, QStringLiteral("Only Wayland Glance may configure input delays"));
            return;
        }
        m_keyboardDelayMs = std::min(keyboardMs, 10000u);
        m_mouseDelayMs = std::min(mouseMs, 10000u);
        m_observation.invalidate();
    }

    Q_SCRIPTABLE QString Layout() const
    {
        QJsonArray layout;
        const auto outputs = workspace()->outputs();
        for (const auto *output : outputs) {
            const auto rect = output->geometryF();
            layout.append(QJsonObject{
                {"name", output->name()}, {"x", rect.x()}, {"y", rect.y()},
                {"width", rect.width()}, {"height", rect.height()},
            });
        }
        return QString::fromUtf8(QJsonDocument(layout).toJson(QJsonDocument::Compact));
    }

    Q_SCRIPTABLE QString ObserveGaze(const QString &target, double x, double y, const QString &sideOutput, double sideX, bool monitorsOnly, const QString &layout)
    {
        return observe(target, {x, y}, sideOutput, sideX, monitorsOnly, layout, nullptr);
    }

    Q_SCRIPTABLE QString TraceGaze(const QString &target, double x, double y, const QString &sideOutput, double sideX, bool monitorsOnly, const QString &layout)
    {
        QJsonObject trace;
        const QString result = observe(target, {x, y}, sideOutput, sideX, monitorsOnly, layout, &trace);
        trace.insert("result", result);
        return QString::fromUtf8(QJsonDocument(trace).toJson(QJsonDocument::Compact));
    }

    Q_SCRIPTABLE QString ArmCorrection(quint32 serial)
    {
        if (!calledByApp() || waylandServer()->isScreenLocked() || input()->qtButtonStates() != Qt::NoButton
            || waylandServer()->seat()->isDrag()) {
            return {};
        }
        m_correctionSerial = serial;
        m_correctionTimer.start(10000);
        effects->addRepaintFull();
        return QString::fromLatin1(m_gazeDecision.isValid() && m_gazeDecision.elapsed() <= 500
            ? m_gazeReason : "no_recent_kwin_decision");
    }

    Q_SCRIPTABLE void CancelCorrection(quint32 serial)
    {
        if (calledByApp() && serial == m_correctionSerial) {
            hideCorrection();
        }
    }

private:
    void hideCorrection()
    {
        if (m_correctionTimer.isActive()) {
            m_correctionTimer.stop();
            effects->addRepaintFull();
        }
    }

    bool calledByApp() const
    {
        const auto owner = QDBusConnection::sessionBus().interface()->serviceOwner(app);
        return calledFromDBus() && owner.isValid() && owner.value() == message().service();
    }

    static QJsonValue rectangle(const Window *window)
    {
        if (!window) {
            return QJsonValue::Null;
        }
        const auto frame = window->frameGeometry();
        return QJsonArray{frame.x(), frame.y(), frame.width(), frame.height()};
    }

    const char *inputBlock() const
    {
        if (waylandServer()->isScreenLocked() || workspace()->showingDesktop()) {
            return "desktop_unavailable";
        }
        if (input()->qtButtonStates() != Qt::NoButton || workspace()->moveResizeWindow()
            || waylandServer()->seat()->isDrag()) {
            return "mouse_button_or_drag";
        }
        if (input()->pointer()->isConstrained()) {
            return "pointer_constrained";
        }
        if (m_typing.isValid() && m_typing.elapsed() < m_keyboardDelayMs) {
            return "recent_typing";
        }
        return m_motion.elapsed() < m_mouseDelayMs ? "recent_mouse_input" : nullptr;
    }

    QString observe(const QString &target, const QPointF &gaze, const QString &sideOutput,
                    double sideX, bool monitorsOnly, const QString &layout, QJsonObject *trace)
    {
        if (!calledByApp()) {
            if (trace) {
                trace->insert("reason", "unauthorized_sender");
            }
            return QStringLiteral("denied");
        }
        const auto report = [this, trace](const char *result, const char *reason) {
            m_gazeReason = reason;
            m_gazeDecision.start();
            if (trace) {
                trace->insert("reason", reason);
            }
            return QString::fromLatin1(result);
        };
        if (trace) {
            trace->insert("active", rectangle(workspace()->activeWindow()));
        }
        if (target.isEmpty() && sideOutput.isEmpty()) {
            m_observation.invalidate();
            return report("unchanged", "no_gaze_point");
        }
        if (layout != Layout()) {
            m_observation.invalidate();
            return report("layout-changed", "layout_changed");
        }
        if (const auto *reason = inputBlock()) {
            m_observation.invalidate();
            return report("busy", reason);
        }

        const auto outputs = workspace()->outputs();
        const QString &outputName = target.isEmpty() ? sideOutput : target;
        const auto found = std::ranges::find(outputs, outputName, &LogicalOutput::name);
        if (found == outputs.end()) {
            m_observation.invalidate();
            return report("layout-changed", "output_missing");
        }
        auto *output = *found;
        const auto current = input()->globalPointer();
        const bool sameOutput = output->geometryF().contains(current);
        if (sameOutput && monitorsOnly) {
            m_observation.invalidate();
            return report("unchanged", "monitors_only");
        }
        auto *desktop = VirtualDesktopManager::self()->currentDesktop(output);
        QPointer<Window> window;

        // An ordinary gaze on a different output always takes precedence.
        const auto pair = sameOutput && sideOutput == outputName && std::isfinite(sideX)
            ? sideBySide(output, desktop) : std::nullopt;
        if (pair) {
            const auto [left, right] = *pair;
            const double boundary = std::midpoint(left->frameGeometry().right(), right->frameGeometry().left());
            constexpr double deadZone = 64.0;
            if (trace) {
                trace->insert("mode", "horizontal");
                trace->insert("side_x", sideX);
                trace->insert("pair_left", rectangle(left));
                trace->insert("pair_right", rectangle(right));
            }
            if (std::abs(sideX - boundary) < deadZone) {
                m_observation.invalidate();
                return report("unchanged", "horizontal_dead_zone");
            }
            window = sideX < boundary ? left : right;
            const auto frame = window->frameGeometry();
            if (sideX < frame.left() || sideX >= frame.right()) {
                m_observation.invalidate();
                return report("unchanged", "outside_horizontal_pair");
            }
        } else {
            if (target.isEmpty() || !std::isfinite(gaze.x()) || !std::isfinite(gaze.y())
                || !output->geometryF().contains(gaze)) {
                m_observation.invalidate();
                return report("unchanged", target.isEmpty() ? "no_horizontal_pair" : "point_outside_output");
            }
            window = windowAtGaze(output, desktop, gaze, trace);
        }

        const bool gap = m_observation.isValid() && m_observation.elapsed() >= 240;
        const bool fresh = !m_observation.isValid() || gap || m_target != outputName;
        if (trace && (fresh || window != m_gazeWindow)) {
            trace->insert("dwell_reset", gap ? "sample_gap" : fresh ? "new_output_or_observation" : "window_changed");
        }
        if (fresh) {
            m_target = outputName;
            m_outputDwell.start();
        }
        if (fresh || window != m_gazeWindow) {
            m_gazeWindow = window;
            m_windowDwell.start();
        }
        m_observation.start();

        if (trace) {
            trace->insert("candidate", rectangle(window));
            trace->insert("window_ms", m_windowDwell.elapsed());
            trace->insert("output_ms", m_outputDwell.elapsed());
            const auto *pointerOutput = workspace()->outputAt(current);
            if (pointerOutput) {
                trace->insert("pointer_output", pointerOutput->name());
            }
        }
        if (sameOutput) {
            if (!window) {
                return report("unchanged", "no_eligible_window");
            }
            if (window == workspace()->activeWindow()) {
                return report("unchanged", "already_active");
            }
            if (m_windowDwell.elapsed() < 500) {
                return report("waiting", "window_dwell");
            }
            workspace()->activateWindow(window);
            if (trace) {
                trace->insert("active_after", rectangle(workspace()->activeWindow()));
            }
            return report("focused", "window_activation_requested");
        }

        if (m_outputDwell.elapsed() < 300) {
            return report("waiting", "output_dwell");
        }
        if (!window || m_windowDwell.elapsed() < 300) {
            window = lastWindow(output, desktop);
            if (trace) {
                trace->insert("fallback", rectangle(window));
            }
        }

        remember(current);
        const auto rect = output->geometryF();
        const auto saved = m_positions.value(outputName, rect.center());
        // Keep the restored position clear of shared edges, even with fractional scaling.
        const auto insetX = std::min(24.0, rect.width() / 4.0);
        const auto insetY = std::min(24.0, rect.height() / 4.0);
        const QPointF destination(
            std::clamp(saved.x(), rect.left() + insetX, rect.right() - insetX),
            std::clamp(saved.y(), rect.top() + insetY, rect.bottom() - insetY));
        input()->warpPointer(destination);
        const auto actual = input()->globalPointer();
        if (!rect.contains(actual) || (actual - destination).manhattanLength() > 2.0) {
            m_observation.invalidate();
            return report("busy", "cursor_warp_incomplete");
        }

        workspace()->activateWindow(window);
        if (trace) {
            trace->insert("active_after", rectangle(workspace()->activeWindow()));
        }
        return report("switched", "output_activation_requested");
    }

    void pointerMotion(PointerMotionEvent *event) override
    {
        if (!event->warp) {
            noteMouseInput();
        }
    }

    void pointerAxis(PointerAxisEvent *) override
    {
        noteMouseInput();
    }

    void noteMouseInput()
    {
        m_motion.restart();
        if (m_mouseDelayMs != 0) {
            m_observation.invalidate();
        }
    }

    void pointerButton(PointerButtonEvent *event) override
    {
        noteMouseInput();
        if (!m_correctionTimer.isActive() || waylandServer()->isScreenLocked()) {
            return;
        }
        if (event->state == PointerButtonState::Pressed && event->button == Qt::LeftButton) {
            hideCorrection();
            auto call = QDBusMessage::createMethodCall(app, path, app, "CorrectionTarget");
            call.setArguments({m_correctionSerial, event->position.x(), event->position.y()});
            QDBusConnection::sessionBus().call(call, QDBus::NoBlock);
        }
    }

    void keyboardKey(KeyboardKeyEvent *event) override
    {
        if (event->state == KeyboardKeyState::Released) {
            return;
        }
        const auto key = event->key;
        constexpr Qt::Key editingKeys[] = {
            Qt::Key_Backspace, Qt::Key_Delete, Qt::Key_Return, Qt::Key_Enter,
            Qt::Key_Tab, Qt::Key_Backtab, Qt::Key_Multi_key,
            Qt::Key_Left, Qt::Key_Right, Qt::Key_Up, Qt::Key_Down,
            Qt::Key_Home, Qt::Key_End,
        };
        const bool insertsText = std::ranges::any_of(event->text, [](QChar character) {
            return character.isPrint();
        });
        if (insertsText || std::ranges::find(editingKeys, key) != std::end(editingKeys)
            || (key >= Qt::Key_Dead_Grave && key <= Qt::Key_Dead_Longsolidusoverlay)) {
            m_typing.start();
            if (m_keyboardDelayMs != 0) {
                m_observation.invalidate();
            }
        }
    }

    static bool shownOnDesktop(const Window *window, VirtualDesktop *desktop)
    {
        const auto *activities = workspace()->activities();
        return window && !window->isDeleted() && window->isShown() && !window->isMinimized()
            && window->isOnDesktop(desktop) && (!activities || window->isOnActivity(activities->current()));
    }

    static bool focusable(const Window *window, LogicalOutput *output)
    {
        return window->output() == output && (window->isNormalWindow() || window->isDialog())
            && window->wantsInput();
    }

    static Window *windowAtGaze(LogicalOutput *output, VirtualDesktop *desktop, const QPointF &point, QJsonObject *trace)
    {
        const auto &stack = workspace()->stackingOrder();
        for (auto it = stack.crbegin(); it != stack.crend(); ++it) {
            auto *window = *it;
            if (!shownOnDesktop(window, desktop) || !window->hitTest(point)) {
                continue;
            }
            const auto frame = window->frameGeometry();
            const auto marginX = std::min(32.0, frame.width() / 8.0);
            const auto marginY = std::min(32.0, frame.height() / 8.0);
            const auto interior = frame.adjusted(marginX, marginY, -marginX, -marginY);
            const bool canFocus = focusable(window, output);
            const bool inside = interior.contains(point);
            if (trace) {
                trace->insert("hit", rectangle(window));
                trace->insert("hit_result", !canFocus ? "ineligible" : !inside ? "near_window_edge" : "eligible");
            }
            return canFocus && inside ? window : nullptr;
        }
        if (trace) {
            trace->insert("hit_result", "no_window_at_point");
        }
        return nullptr;
    }

    static std::optional<std::pair<Window *, Window *>> sideBySide(LogicalOutput *output, VirtualDesktop *desktop)
    {
        const auto rect = output->geometryF();
        const double y = rect.center().y();
        auto *left = windowAtGaze(output, desktop, {rect.left() + rect.width() * 0.25, y}, nullptr);
        auto *right = windowAtGaze(output, desktop, {rect.left() + rect.width() * 0.75, y}, nullptr);
        if (!left || !right || left == right) {
            return std::nullopt;
        }
        const auto a = left->frameGeometry();
        const auto b = right->frameGeometry();
        const double verticalOverlap = std::min(a.bottom(), b.bottom()) - std::max(a.top(), b.top());
        const double gap = b.left() - a.right();
        if (gap < 0.0 || gap > rect.width() * 0.15 || verticalOverlap < rect.height() * 0.5) {
            return std::nullopt;
        }
        return std::pair{left, right};
    }

    void remember(const QPointF &pos)
    {
        if (const auto *output = workspace()->outputAt(pos);
            output && output->geometryF().contains(pos)) {
            m_positions.insert(output->name(), pos);
        }
    }

    void noteActivation(Window *window)
    {
        m_history.removeIf([window](const auto &entry) { return !entry || entry == window; });
        if (window && (window->isNormalWindow() || window->isDialog())) {
            m_history.append(window);
        }
    }

    Window *lastWindow(LogicalOutput *output, VirtualDesktop *desktop) const
    {
        const auto works = [output, desktop](const Window *window) {
            return shownOnDesktop(window, desktop) && focusable(window, output);
        };
        for (auto it = m_history.crbegin(); it != m_history.crend(); ++it) {
            if (works(*it)) {
                return it->data();
            }
        }
        const auto &stack = workspace()->stackingOrder();
        for (auto it = stack.crbegin(); it != stack.crend(); ++it) {
            if (works(*it)) {
                return *it;
            }
        }
        return nullptr;
    }

    quint32 m_keyboardDelayMs = 1500;
    quint32 m_mouseDelayMs = 450;
    QElapsedTimer m_motion;
    QElapsedTimer m_typing;
    QTimer m_correctionTimer;
    quint32 m_correctionSerial = 0;
    QElapsedTimer m_gazeDecision;
    const char *m_gazeReason = "no_recent_kwin_decision";
    QElapsedTimer m_observation;
    QElapsedTimer m_outputDwell;
    QElapsedTimer m_windowDwell;
    QString m_target;
    QPointer<Window> m_gazeWindow;
    QList<QPointer<Window>> m_history;
    QHash<QString, QPointF> m_positions;
    bool m_registered = false;
};
}

KWIN_EFFECT_FACTORY_SUPPORTED_ENABLED(GlanceEffect, "metadata.json",
    return waylandServer() && input();,
    return false;)

#include "effect.moc"
