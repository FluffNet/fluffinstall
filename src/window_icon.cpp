#include <QApplication>
#include <QIcon>
#include <QQmlApplicationEngine>
#include <QQmlContext>

#if __has_include(<KLocalizedQmlContext>)
#include <KLocalizedQmlContext>
#define FLUFFINSTALL_HAS_KI18N 1
#else
#define FLUFFINSTALL_HAS_KI18N 0
#endif

// Plasma's native file picker requires a widget-capable application.
extern "C" QGuiApplication *new_fluffinstall_application(int *argc, char **argv)
{
    return new QApplication(*argc, argv);
}

extern "C" void set_fluffinstall_window_icon()
{
    // Set the icon before QML creates the first application window.
    QGuiApplication::setWindowIcon(
        QIcon(QStringLiteral("/usr/share/pixmaps/flufflinux-logo.svg")));
}

extern "C" void configure_fluffinstall_qml_context(void *enginePointer)
{
#if FLUFFINSTALL_HAS_KI18N
    auto *engine = static_cast<QQmlApplicationEngine *>(enginePointer);
    if (engine != nullptr) {
        KLocalization::setupLocalizedContext(engine);
    }
#else
    Q_UNUSED(enginePointer);
#endif
}
