import QtQuick
import QtQuick.Controls
import QtTest
import "../qml"

TestCase {
    id: suite
    name: "DriveEncryption"
    width: 920
    height: 600
    visible: true
    when: windowShown

    QtObject {
        id: mock
        property bool available: true
        function tpmAvailable() { return available }
        property string exported: ""
        property bool writable: true
        function saveRecoveryKey(url, key) {
            if (writable)
                exported = key
            return writable
        }
        property int count: 0
        readonly property string latestKey: "0123-4567-89AB-CDEF-0123-4567-89AB-" + String(count).padStart(4, "0")
        function newRecoveryKey() {
            ++count
            return latestKey
        }
    }

    EncryptionDialog {
        id: dialog
        encryptionBackend: mock
    }

    function control(label) {
        return findChild(dialog.contentItem, label)
    }

    function cleanup() {
        dialog.close()
        tryCompare(dialog, "visible", false)
        dialog.clearSettings()
        mock.available = true
    }

    function test_passwordRules() {
        dialog.configure(true)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        const first = control("first")
        const second = control("second")
        const apply = control("apply")
        for (const value of ["", "x".repeat(513), "é", "שלום", "🔑", "a\nb", "a\0b"]) {
            first.text = second.text = value
            verify(!apply.enabled)
        }
        for (const value of ["a", " ", "x".repeat(512), " !Ab3~ "]) {
            first.text = value
            verify(!apply.enabled)
            second.text = value
            verify(apply.enabled)
        }
        apply.click()
        compare(dialog.key, " !Ab3~ ")
    }

    function test_passwordPreview() {
        dialog.configure(true)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        const preview = control("firstEye")
        const confirmPreview = control("secondEye")
        const fields = [control("first"), control("second")]
        for (const field of fields) {
            compare(field.echoMode, TextInput.Password)
            field.text = "example password"
        }
        waitForRendering(preview)
        mouseClick(preview)
        compare(fields[0].displayText, "example password")
        compare(fields[1].echoMode, TextInput.Password)
        mouseClick(confirmPreview)
        mouseClick(preview)
        compare(fields[0].echoMode, TextInput.Password)
        compare(fields[1].displayText, "example password")
        mouseClick(confirmPreview)
        for (const field of fields) {
            compare(field.echoMode, TextInput.Password)
            compare(field.text, "example password")
        }
        verify(control("apply").enabled)
        preview.click()
        confirmPreview.click()
        control("tpm").click()
        verify(!confirmPreview.checked)
        verify(!preview.visible && !preview.checked)
        control("password").click()
        preview.click()
        control("enable").click()
        verify(!preview.checked)
        control("enable").click()
        preview.click()
        dialog.reject()
        tryCompare(dialog, "visible", false)
        verify(!preview.checked)
        for (const field of fields)
            compare(field.text, "")
    }

    function test_saveRecoveryKey() {
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        const save = control("saveKey")
        const picker = control("saveDialog")
        const status = control("saveStatus")
        verify(save.visible && save.enabled)
        save.click()
        tryCompare(picker, "visible", true)
        verify(picker.selectedFile.toString().endsWith("/flufflinux-recovery-key"))
        picker.reject()
        compare(mock.exported, "")
        compare(status.text, "")
        mock.writable = false
        picker.accepted()
        verify(!status.success && status.text.length > 0)
        mock.writable = true
        picker.accepted()
        compare(mock.exported, control("recovery").text)
        verify(status.success)
        verify(!control("saved").checked && !control("apply").enabled)
        control("password").click()
        verify(!save.visible)
        control("tpm").click()
        compare(status.text, "")
        verify(control("recovery").text !== mock.exported)
    }

    function test_recoveryKeySelection() {
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        const field = control("recovery")
        tryVerify(() => field.visible && field.width > 100)
        waitForRendering(field)
        mouseDrag(field, 2, field.height / 2, field.width - 4, 0)
        compare(field.selectedText, mock.latestKey)
        keyClick(Qt.Key_Backspace)
        compare(field.text, mock.latestKey)
        field.deselect()
        keySequence(StandardKey.SelectAll)
        compare(field.selectedText, mock.latestKey)
    }

    function test_cancelKeepsOff() {
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        control("saved").click()
        dialog.reject()
        tryCompare(dialog, "visible", false)
        compare(dialog.mode, "off")
        compare(dialog.key, "")
        compare(control("recovery").text, "")
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        compare(control("enable").checked, false)
    }

    function test_freshRecoveryKey() {
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        const field = control("recovery")
        const first = field.text
        control("saved").click()
        control("password").click()
        compare(field.text, "")
        control("tpm").click()
        verify(field.text !== first)
        verify(!control("saved").checked && !control("apply").enabled)
        const second = field.text
        control("saved").click()
        control("enable").click()
        control("enable").click()
        verify(field.text !== second)
        verify(!control("saved").checked && !control("apply").enabled)
        const applied = field.text
        control("saved").click()
        control("apply").click()
        tryCompare(dialog, "visible", false)
        compare(dialog.key, applied)

        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        const proposed = field.text
        verify(proposed !== applied && proposed.length === 39)
        verify(!control("saved").checked && !control("apply").enabled)
        dialog.reject()
        tryCompare(dialog, "visible", false)
        compare(dialog.key, applied)

        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        const replacement = field.text
        verify(replacement !== proposed && replacement !== applied)
        control("saved").click()
        control("apply").click()
        tryCompare(dialog, "visible", false)
        compare(dialog.key, replacement)
    }

    function test_disable() {
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        control("saved").click()
        control("apply").click()
        tryCompare(dialog, "visible", false)
        compare(dialog.mode, "tpm")
        const applied = dialog.key
        dialog.configure(false)
        tryCompare(dialog, "opened", true)
        control("enable").click()
        compare(dialog.mode, "tpm")
        compare(dialog.key, applied)
        compare(control("apply").text, "Apply")
        control("apply").click()
        tryCompare(dialog, "visible", false)
        compare(dialog.statusText, "Off")
        compare(dialog.key, "")
    }

    function test_defaults_data() {
        return [
            { tag: "internal", portable: false, available: true, tpm: true },
            { tag: "portable", portable: true, available: true, tpm: false },
            { tag: "no TPM", portable: false, available: false, tpm: false }
        ]
    }

    function test_defaults(data) {
        mock.available = data.available
        dialog.configure(data.portable)
        tryCompare(dialog, "opened", true)
        compare(dialog.background.color, Qt.rgba(244/255, 247/255, 251/255, 1))
        compare(control("first").background.color, Qt.rgba(1, 1, 1, 1))
        compare(dialog.statusText, "Off")
        compare(control("enable").checked, false)
        compare(control("tpm").visible, false)
        compare(control("password").visible, false)
        compare(control("first").visible, false)
        compare(control("recovery").visible, false)
        compare(dialog.width, 560)
        waitForRendering(dialog.contentItem)
        const cancel = control("cancel")
        const apply = control("apply")
        verify(apply.width > 0 && apply.height > 0)
        compare(cancel.width, apply.width)
        compare(cancel.height, apply.height)
        const collapsedHeight = dialog.height
        compare(control("recovery").text, "")
        compare(control("apply").enabled, false)
        control("enable").click()
        tryVerify(() => dialog.height > collapsedHeight)
        compare(dialog.width, 680)
        compare(control("tpm").visible, true)
        compare(control("password").visible, true)
        compare(control("tpm").checked, data.tpm)
        compare(control("password").checked, !data.tpm)
        compare(control("apply").enabled, false)
        if (data.tpm) {
            compare(control("recovery").text, mock.latestKey)
            control("saved").click()
        } else {
            control("first").text = "an example password"
            control("second").text = "something different"
            compare(control("apply").enabled, false)
            control("second").text = control("first").text
        }
        verify(control("apply").enabled)
        compare(dialog.mode, "off")
        compare(dialog.key, "")
        waitForRendering(dialog.contentItem)
        compare(cancel.width, apply.width)
        compare(cancel.height, apply.height)
        verify(dialog.height <= height)
        control("apply").click()
        tryCompare(dialog, "visible", false)
        compare(dialog.mode, data.tpm ? "tpm" : "password")
        compare(dialog.statusText, data.tpm ? "On (TPM)" : "On (Password)")
        compare(dialog.key, data.tpm ? mock.latestKey : "an example password")
        dialog.configure(data.portable)
        tryCompare(dialog, "opened", true)
        compare(control("enable").checked, true)
        control("enable").click()
        tryCompare(dialog, "height", collapsedHeight)
        compare(dialog.width, 560)
        compare(control("apply").enabled, true)
        dialog.reject()
        tryCompare(dialog, "visible", false)
        compare(dialog.mode, data.tpm ? "tpm" : "password")
    }
}
