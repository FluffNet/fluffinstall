import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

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
    width: 560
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

    function configure(isPortable) {
        portable = isPortable
        tpmAvailable = encryptionBackend.tpmAvailable()
        // Opening the dialog only proposes a method. Apply commits it.
        enabledBox.checked = mode !== "off"
        tpm.checked = tpmAvailable && (mode === "tpm" || (mode === "off" && !portable))
        password.checked = !tpm.checked
        replacing = mode === "password"
        recovery.text = mode === "tpm" ? key : ""
        saved.checked = mode === "tpm"
        open()
        enabledBox.forceActiveFocus()
    }

    function clearSettings() {
        mode = "off"
        key = ""
    }

    function prepareRecovery() {
        if (enabledBox.checked && tpm.checked && !recovery.text.length)
            recovery.text = encryptionBackend.newRecoveryKey()
    }

    onOpened: prepareRecovery()
    onClosed: {
        first.clear()
        second.clear()
        recovery.clear()
        saved.checked = false
    }

    contentItem: ColumnLayout {
        spacing: 10
        CheckBox {
            id: enabledBox
            objectName: "enable"
            text: "Enable Drive encryption (LUKS2)"
            font.bold: true
            onToggled: dialog.prepareRecovery()
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            text: enabledBox.checked ? "LUKS2 encrypts your system, files and swap. The EFI partition containing the boot files stays unencrypted."
                : "Your system and files will be installed without encryption."
        }
        RadioButton {
            id: tpm
            objectName: "tpm"
            enabled: enabledBox.checked && dialog.tpmAvailable
            text: dialog.tpmAvailable ? "Unlock automatically with TPM 2.0" : "TPM 2.0 unavailable"
            onToggled: dialog.prepareRecovery()
        }
        RadioButton {
            id: password
            objectName: "password"
            enabled: enabledBox.checked
            text: "Enter a password at startup"
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            text: "A password lets you unlock a portable drive on other computers."
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: enabledBox.checked && tpm.checked
            spacing: 8
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "TPM unlocks this drive on this computer. It cannot prevent changes to the boot files."
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "Save this recovery key separately in case your hardware changes. Photograph it or copy it with the dashes, then clear clipboard history."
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
            }
            RowLayout {
                CheckBox {
                    id: saved
                    objectName: "saved"
                    text: "I saved my recovery key"
                }
                Item { Layout.fillWidth: true }
                InstallerButton {
                    horizontalPadding: 14
                    implicitHeight: 36
                    text: "Copy key"
                    icon.name: "edit-copy"
                    enabled: recovery.length > 0
                    onClicked: {
                        recovery.selectAll()
                        recovery.copy()
                    }
                    ToolTip.visible: hovered
                    ToolTip.text: "Clipboard history may keep a copy."
                }
            }
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: enabledBox.checked && password.checked
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "Use 12-128 English letters, numbers, spaces or symbols. Without this password, you cannot recover your files."
            }
            Entry {
                id: first
                objectName: "first"
                Layout.fillWidth: true
                placeholderText: dialog.replacing ? "Enter a new password or cancel to keep the current one" : "Password"
                echoMode: TextInput.Password
                onAccepted: second.forceActiveFocus()
            }
            Entry {
                id: second
                objectName: "second"
                Layout.fillWidth: true
                placeholderText: "Confirm password"
                echoMode: TextInput.Password
                onAccepted: if (apply.enabled) apply.click()
            }
            Label {
                visible: text.length > 0
                color: "#bd2424"
                text: first.length > 128 ? "Use at most 128 characters."
                    : first.length && !/^[ -~]+$/.test(first.text) ? "Use printable ASCII characters."
                    : second.length && first.text !== second.text ? "Passwords do not match." : ""
            }
        }
        RowLayout {
            Layout.fillWidth: true
            Layout.topMargin: 8
            Item { Layout.fillWidth: true }
            InstallerButton {
                text: "Cancel"
                icon.name: "dialog-cancel"
                onClicked: dialog.reject()
            }
            InstallerButton {
                id: apply
                horizontalPadding: 14
                objectName: "apply"
                text: "Apply"
                icon.name: "dialog-ok-apply"
                enabled: !enabledBox.checked ? dialog.mode !== "off" : (tpm.checked
                    ? dialog.tpmAvailable && saved.checked && recovery.length === 39
                    : password.checked && /^[ -~]{12,128}$/.test(first.text)
                      && first.text.trim().length > 0 && first.text === second.text)
                onClicked: {
                    dialog.mode = !enabledBox.checked ? "off" : tpm.checked ? "tpm" : "password"
                    dialog.key = !enabledBox.checked ? "" : tpm.checked ? recovery.text : first.text
                    dialog.accept()
                }
            }
        }
    }
}
