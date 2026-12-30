import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Standalone Omarchy panel entry point for TinyASR.
// Summoned from the System Tray icon (`quickshell ipc -p /usr/share/omarchy/shell call shell toggle io.github.sh-31.tinyasr ""`)
// or via `omarchy-shell shell toggle io.github.sh-31.tinyasr`.
Item {
  id: root

  property var shell: null
  property var manifest: null
  property bool opened: false

  readonly property string pluginId: (manifest && manifest.id) ? String(manifest.id) : "io.github.sh-31.tinyasr"
  readonly property var svc: (shell && typeof shell.serviceFor === "function")
    ? shell.serviceFor(root.pluginId)
    : null

  Translations { id: i18n; directory: Qt.resolvedUrl("i18n") }

  function open(payloadJson) {
    if (payloadJson && String(payloadJson).trim() !== "") {
      try {
        var p = JSON.parse(String(payloadJson))
        if (p && (p.tab === "dictate" || p.tab === "settings" || p.tab === "history")) {
          controlContent.activeTab = p.tab
        }
      } catch (e) {}
    }
    opened = true
    if (svc) {
      svc.ensureConnected()
      svc.refreshLangs()
      svc.refreshMics()
      svc.refreshVocab()
      if (controlContent.activeTab === "history") svc.refreshHistory()
    }
    Qt.callLater(function() { keyCatcher.forceActiveFocus() })
  }

  function close() {
    opened = false
  }

  function toggle() {
    if (opened) close()
    else open("")
  }

  function dismiss() {
    if (shell && typeof shell.hide === "function") shell.hide(root.pluginId)
    else close()
  }

  IpcHandler {
    target: "tinyasr"
    function open(): void { root.open("") }
    function close(): void { root.close() }
    function show(): void { root.open("") }
    function hide(): void { root.close() }
    function toggle(): void { root.toggle() }
    function tab(name: string): void {
      if (name === "dictate" || name === "settings" || name === "history") {
        controlContent.activeTab = name
      }
      root.open("")
    }
  }

  Connections {
    target: root.svc
    function onHistoryUpdated() {
      if (root.opened && controlContent.activeTab === "history" && root.svc) {
        root.svc.refreshHistory()
      }
    }
  }

  OverlayWindow {
    id: win
    shown: root.opened
    shownKeyboardFocus: WlrKeyboardFocus.OnDemand
    WlrLayershell.namespace: "tinyasr-panel"

    MouseArea {
      anchors.fill: parent
      onClicked: root.dismiss()
    }

    BorderSurface {
      id: card
      anchors.centerIn: parent
      width: Math.min(parent.width - Style.space(32), Style.space(416))
      height: Math.min(parent.height - Style.space(48), controlContent.implicitHeight + Style.space(32))
      color: Commons.Color.popups.background
      borderSpec: Border.surfaceSpec("popups", "border", Commons.Color.popups.border, Math.max(1, Style.space(2)))
      radius: Style.cornerRadius
      opacity: win.contentRevealed && root.opened ? 1 : 0
      scale: win.contentRevealed && root.opened ? 1 : 0.96
      Behavior on opacity { NumberAnimation { duration: Style.duration(160); easing.type: Easing.OutCubic } }
      Behavior on scale {
        NumberAnimation {
          duration: Style.duration(160)
          easing.type: Easing.Bezier
          easing.bezierCurve: Style.easeOut
        }
      }

      MouseArea {
        anchors.fill: parent
      }

      PanelKeyCatcher {
        id: keyCatcher
        anchors.fill: parent
        anchors.margins: Style.space(16)
        blocked: controlContent.inputFocused
        onCloseRequested: root.dismiss()

        ControlContent {
          id: controlContent
          width: parent.width
          svc: root.svc
          i18n: i18n
          keyCatcher: keyCatcher
          onRequestClose: root.dismiss()
        }
      }
    }
  }
}
