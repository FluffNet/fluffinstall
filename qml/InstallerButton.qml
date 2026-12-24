import QtQuick
import QtQuick.Controls

Button {
    id: installerButton
    implicitHeight: 44
    font.pixelSize: 15
    hoverEnabled: true
    highlighted: activeFocus
    palette.buttonText: enabled ? "#202020" : "#777777"
    palette.highlightedText: enabled ? "#202020" : "#777777"
    icon.color: enabled ? "#202020" : "#777777"

    Keys.onPressed: function(event) {
        if (event.key !== Qt.Key_Return && event.key !== Qt.Key_Enter)
            return
        event.accepted = true
        if (installerButton.enabled && !event.isAutoRepeat)
            installerButton.clicked()
    }

    background: Rectangle {
        implicitWidth: 80
        implicitHeight: 44
        radius: 3
        border.width: installerButton.activeFocus || installerButton.highlighted ? 2 : 1
        border.color: installerButton.activeFocus || installerButton.highlighted
                      ? "#820101"
                      : installerButton.hovered && installerButton.enabled
                        ? "#777777" : "#9a9a9a"

        gradient: Gradient {
            GradientStop {
                position: 0
                color: !installerButton.enabled ? "#eeeeee"
                     : installerButton.down ? "#c8c8c8"
                     : installerButton.hovered ? "#ffffff"
                     : "#f8f8f8"
            }
            GradientStop {
                position: 1
                color: !installerButton.enabled ? "#d7d7d7"
                     : installerButton.down ? "#e7e7e7"
                     : installerButton.hovered ? "#dedede"
                     : "#d2d2d2"
            }
        }
    }
}
