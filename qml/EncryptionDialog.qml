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
    width: 540
    padding: 20
    modal: true
    focus: true
    closePolicy: Popup.CloseOnEscape

    function configure(isPortable) {
        portable = isPortable
        tpmAvailable = encryptionBackend.tpmAvailable()
        // Opening the dialog only proposes a method. Apply commits it.
        enabledBox.checked = true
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
            text: "Encrypt this drive with LUKS2"
            font.bold: true
            onToggled: dialog.prepareRecovery()
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            text: enabledBox.checked ? "Protects your system, files and swap. The boot partition stays unencrypted."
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
            text: "Choose a password for portable drives so you can unlock them on other computers."
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: enabledBox.checked && tpm.checked
            spacing: 8
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "This computer can unlock the drive without a password. TPM alone cannot protect against changes to the boot files."
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: "Copy or photograph this recovery key, including the dashes. Store it separately. You may need it after hardware changes. Clear clipboard history after copying."
            }
            TextField {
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
                Button {
                    text: "Copy key"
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
                text: "Use 12-128 English letters, numbers, spaces or symbols. If you forget the password, you cannot recover your files."
            }
            TextField {
                id: first
                objectName: "first"
                Layout.fillWidth: true
                placeholderText: dialog.replacing ? "Enter a new password or cancel to keep the current one" : "Password"
                echoMode: TextInput.Password
                onAccepted: second.forceActiveFocus()
            }
            TextField {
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
            Button {
                text: "Cancel"
                onClicked: dialog.reject()
            }
            Button {
                id: apply
                objectName: "apply"
                text: enabledBox.checked ? "Apply encryption" : "Turn off encryption"
                highlighted: true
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
