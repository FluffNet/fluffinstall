import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Dialogs as Dialogs
import QtCore

Dialog {
    id: dialog
    required property var encryptionBackend
    property bool portable: false
    property bool tpmAvailable: false
    property string mode: "off"
    readonly property string statusText: mode === "off" ? "Off"
        : mode === "tpm" ? "On (TPM)" : "On (Password)"
    property string key: ""
    property bool replacing: false

    title: "Drive encryption"
    anchors.centerIn: parent
    width: enabledBox.checked ? 680 : 560
    padding: 20
    modal: true
    focus: true
    closePolicy: Popup.CloseOnEscape

    // Keep Fusion controls legible on the installer's light surface even
    // when Plasma supplies a dark application palette.
    palette.window: "#f4f7fb"
    palette.windowText: "#202020"
    palette.text: "#202020"
    palette.base: "white"
    palette.button: "#eeeeee"
    palette.buttonText: "#202020"
    palette.highlight: "#820101"
    palette.highlightedText: "white"
    palette.placeholderText: "#58677c"
    palette.disabled.windowText: "#657184"
    palette.disabled.text: "#657184"

    background: Rectangle {
        color: "#f4f7fb"
        border.color: "#cbd5e1"
        radius: 5
    }

    header: Label {
        text: dialog.title
        color: "#202020"
        font.pixelSize: 24
        font.weight: Font.Light
        leftPadding: dialog.padding
        topPadding: 16
    }

    component Entry: TextField {
        implicitHeight: 36
        color: "#202020"
        placeholderTextColor: "#58677c"
        background: Rectangle {
            color: "white"
            radius: 3
            border.color: parent.activeFocus ? "#820101" : "#a5b1c1"
            border.width: parent.activeFocus ? 2 : 1
        }
    }

    component FieldButton: ToolButton {
        anchors.right: parent.right
        anchors.rightMargin: 2
        anchors.verticalCenter: parent.verticalCenter
        width: 32
        height: 32
        focusPolicy: Qt.TabFocus
        hoverEnabled: true
        icon.width: 22
        icon.height: 22
        icon.color: "#334155"
        ToolTip.visible: hovered
        ToolTip.text: Accessible.name
        background: Rectangle {
            radius: 3
            color: parent.hovered ? "#e6edf5" : "transparent"
            border.color: parent.activeFocus ? "#820101" : "transparent"
        }
    }

    component PasswordEntry: Entry {
        id: field
        leftPadding: 7
        rightPadding: eye.width + 6
        echoMode: eye.checked ? TextInput.Normal : TextInput.Password
        onVisibleChanged: if (!visible) eye.checked = false
        onTextChanged: if (!length) eye.checked = false

        FieldButton {
            id: eye
            objectName: field.objectName + "Eye"
            checkable: true
            icon.name: checked ? "view-visible-off" : "view-visible"
            Accessible.name: checked ? "Hide password" : "Show password"
        }
    }

    function configure(isPortable) {
        portable = isPortable
        tpmAvailable = encryptionBackend.tpmAvailable()
        // Opening the dialog only proposes a method. Apply commits it.
        enabledBox.checked = mode !== "off"
        tpm.checked = tpmAvailable && (mode === "tpm" || (mode === "off" && !portable))
        password.checked = !tpm.checked
        replacing = mode === "password"
        open()
        enabledBox.forceActiveFocus()
    }

    function clearSettings() {
        mode = "off"
        key = ""
    }

    // Keep the applied key unchanged until the user confirms the new one.
    readonly property bool editingTpm: visible && enabledBox.checked && tpm.checked
    onEditingTpmChanged: {
        saveStatus.text = ""
        if (!editingTpm)
            saveDialog.close()
        saved.checked = false
        recovery.text = editingTpm ? encryptionBackend.newRecoveryKey() : ""
    }

    onClosed: {
        first.clear()
        second.clear()
    }

    contentItem: ColumnLayout {
        spacing: 10
        CheckBox {
            id: enabledBox
            objectName: "enable"
            text: "Enable Drive encryption (LUKS)"
            font.weight: Font.Normal
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            visible: enabledBox.checked
            text: "LUKS will encrypt system and user files on this drive."
        }
        RadioButton {
            id: tpm
            objectName: "tpm"
            visible: enabledBox.checked
            enabled: dialog.tpmAvailable
            text: dialog.tpmAvailable ? "Unlock automatically with TPM 2.0"
                : "TPM 2.0 is unavailable or disabled on this computer"
        }
        RadioButton {
            id: password
            objectName: "password"
            visible: enabledBox.checked
            text: "Enter a password to unlock"
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: enabledBox.checked && tpm.checked
            spacing: 8
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "The TPM chip on this computer will unlock this drive automatically during startup.\nIf you move the drive to another computer or reset the TPM chip, then you will need your recovery key."
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "Save the key to another drive, write it down or take a picture. Include the dashes and keep it private."
            }
            Label {
                Layout.fillWidth: true
                visible: dialog.mode === "tpm"
                wrapMode: Text.WordWrap
                text: "Apply replaces your previous recovery key. Cancel keeps it."
            }
            Entry {
                id: recovery
                objectName: "recovery"
                Layout.fillWidth: true
                readOnly: true
                selectByMouse: true
                font.family: "monospace"
                font.pixelSize: 16
                horizontalAlignment: TextInput.AlignHCenter
                placeholderText: "Could not generate a recovery key"
                leftPadding: 38
                rightPadding: 38

                InstallerButton {
                    objectName: "saveKey"
                    anchors.right: parent.right
                    anchors.rightMargin: 6
                    anchors.verticalCenter: parent.verticalCenter
                    width: 32
                    height: 30
                    padding: 0
                    display: AbstractButton.IconOnly
                    icon.width: 20
                    icon.height: 20
                    ToolTip.visible: hovered
                    ToolTip.text: Accessible.name
                    icon.name: "document-save"
                    Accessible.name: "Save recovery key to a file"
                    enabled: recovery.length === 39
                    onClicked: {
                        saveStatus.text = ""
                        saveDialog.selectedFile = StandardPaths.writableLocation(StandardPaths.HomeLocation)
                            + "/flufflinux-recovery-key"
                        saveDialog.open()
                    }
                }
                Dialogs.FileDialog {
                    id: saveDialog
                    objectName: "saveDialog"
                    title: "Save recovery key"
                    fileMode: Dialogs.FileDialog.SaveFile
                    onAccepted: {
                        if (!dialog.editingTpm)
                            return
                        saveStatus.success = dialog.encryptionBackend.saveRecoveryKey(selectedFile, recovery.text)
                        saveStatus.text = saveStatus.success ? "Recovery key saved."
                            : "Could not save the recovery key. Choose a writable folder on a local drive."
                    }
                }
            }
            Label {
                id: saveStatus
                objectName: "saveStatus"
                property bool success: false
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                visible: text.length > 0
                color: success ? "#166534" : "#bd2424"
            }
            CheckBox {
                id: saved
                objectName: "saved"
                text: "I saved the recovery key"
            }
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: enabledBox.checked && password.checked
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "Choose a password you can type during startup.\nThis password unlocks your drive."
            }
            PasswordEntry {
                id: first
                readonly property string problem: /[^ -~]/.test(text)
                    ? "Use A-Z, a-z, numbers, spaces or standard keyboard symbols."
                    : length > 512 ? "Use up to 512 characters." : ""
                objectName: "first"
                Layout.fillWidth: true
                placeholderText: dialog.replacing ? "Enter a new password or cancel to keep the current one" : "Password"
                onAccepted: second.forceActiveFocus()
            }
            PasswordEntry {
                id: second
                objectName: "second"
                Layout.fillWidth: true
                placeholderText: "Confirm password"
                onAccepted: if (apply.enabled) apply.click()
            }
            Label {
                visible: text.length > 0
                color: "#bd2424"
                text: first.problem ? first.problem
                    : second.length && first.text !== second.text ? "Passwords do not match." : ""
            }
        }
        RowLayout {
            id: actions
            readonly property int buttonWidth: Math.ceil(Math.max(cancel.implicitWidth, apply.implicitWidth))
            Layout.fillWidth: true
            Layout.topMargin: 8
            Item { Layout.fillWidth: true }
            InstallerButton {
                id: cancel
                objectName: "cancel"
                Layout.preferredWidth: actions.buttonWidth
                text: "Cancel"
                icon.name: "dialog-cancel"
                onClicked: dialog.reject()
            }
            InstallerButton {
                id: apply
                Layout.preferredWidth: actions.buttonWidth
                horizontalPadding: 14
                objectName: "apply"
                text: "Apply"
                icon.name: "dialog-ok-apply"
                enabled: !enabledBox.checked ? dialog.mode !== "off" : (tpm.checked
                    ? dialog.tpmAvailable && saved.checked && recovery.length === 39
                    : password.checked && first.length > 0 && !first.problem
                      && first.text === second.text)
                onClicked: {
                    dialog.mode = !enabledBox.checked ? "off" : tpm.checked ? "tpm" : "password"
                    dialog.key = !enabledBox.checked ? "" : tpm.checked ? recovery.text : first.text
                    dialog.accept()
                }
            }
        }
    }
}
