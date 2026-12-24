import QtQuick
import QtQuick.Shapes

Item {
    id: glyph
    objectName: "padlockIcon"
    required property bool unlocked
    required property color color
    implicitWidth: 20
    implicitHeight: 20

    Shape {
        anchors.fill: parent
        preferredRendererType: Shape.CurveRenderer
        ShapePath {
            strokeColor: glyph.color
            strokeWidth: 2
            fillColor: "transparent"
            capStyle: ShapePath.FlatCap
            PathSvg {
                path: glyph.unlocked ? "M 7 10 V 6 A 3.5 3.5 0 0 1 14 6 V 6.5"
                                     : "M 7 10 V 7 A 3 3 0 0 1 13 7 V 10"
            }
        }
    }
    Rectangle {
        x: 4
        y: 9
        width: 12
        height: 8
        radius: 1
        color: glyph.color
    }
}
