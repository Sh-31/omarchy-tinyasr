import QtQuick
import Quickshell
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Optional Omarchy bar-widget entry point (can sit directly on the bar strip,
// or leave off the bar and use the System Tray drawer icon + ControlOverlay).
Panel {
  id: root
  moduleName: "io.github.sh-31.tinyasr"
  manageIpc: false

  property bool centredOnBar: false
  readonly property bool showBadge: Boolean(setting("showBadge", true))
  readonly property bool isVerticalBar: Boolean(bar && bar.vertical)
  readonly property var sharedSvc: (bar && bar.shell && typeof bar.shell.serviceFor === "function")
    ? bar.shell.serviceFor("io.github.sh-31.tinyasr")
    : null
  readonly property var svc: sharedSvc ? sharedSvc : fallbackSvc

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  Translations { id: i18n; directory: Qt.resolvedUrl("i18n") }

  Loader {
    id: fallbackLoader
    active: !root.sharedSvc
    sourceComponent: Component {
      Service { embedOverlay: false }
    }
  }
  readonly property var fallbackSvc: fallbackLoader.item

  Connections {
    target: root.svc
    function onHistoryUpdated() {
      if (root.opened && controlContent.activeTab === "history" && root.svc) root.svc.refreshHistory()
    }
  }

  function inMiddleOfBar() {
    var win = root.QsWindow.window
    if (!win) return false
    var at = root.mapToItem(null, root.width / 2, root.height / 2)
    var span = root.isVerticalBar ? win.height : win.width
    var pos = root.isVerticalBar ? at.y : at.x
    return span > 0 && pos > span / 3 && pos < span * 2 / 3
  }

  function openPanel() {
    centredOnBar = inMiddleOfBar()
    root.open()
    if (centredOnBar) Qt.callLater(function() {
      if (root.opened && root.bar && typeof root.bar.setCenterHoverRevealSuppressed === "function") {
        root.bar.setCenterHoverRevealSuppressed(true)
      }
    })
  }

  function togglePanel() {
    if (root.opened) root.close()
    else openPanel()
  }

  onOpenedChanged: {
    if (!opened) {
      if (centredOnBar && bar && typeof bar.setCenterHoverRevealSuppressed === "function") {
        bar.setCenterHoverRevealSuppressed(false)
      }
    } else if (svc) {
      svc.ensureConnected()
      svc.refreshLangs()
      svc.refreshMics()
      svc.refreshVocab()
      if (controlContent.activeTab === "history") svc.refreshHistory()
      Qt.callLater(function() { keyCatcher.forceActiveFocus() })
    }
  }

  WidgetButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    active: !!svc && (svc.phase === "recording" || svc.phase === "transcribing")
    opacity: (!svc || svc.connected) ? 1.0 : 0.55
    text: {
      var icon = (svc && svc.phase === "recording") ? "\u{F036E}" : "\u{F036C}"
      if (!root.showBadge || root.isVerticalBar || !svc) return icon
      return icon + " " + svc.shortBadge(svc.langCode)
    }
    tooltipText: (!svc || !svc.connected)
      ? i18n.t("tooltip.offline")
      : svc.phase === "recording"
        ? i18n.t("tooltip.recording").arg(svc.langLabel)
        : svc.phase === "transcribing"
          ? i18n.t("tooltip.transcribing")
          : i18n.t("tooltip.idle").arg(svc.langLabel)
    onPressed: function(mouseButton) {
      if (mouseButton === Qt.RightButton && svc && svc.connected) svc.toggleRecord()
      else root.togglePanel()
    }
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    centerOnBar: root.centredOnBar
    focusTarget: keyCatcher
    contentWidth: panel.fittedContentWidth(Style.space(392))
    contentHeight: panel.fittedContentHeight(controlContent.implicitHeight, Style.space(590))

    PanelKeyCatcher {
      id: keyCatcher
      anchors.fill: parent
      blocked: controlContent.inputFocused
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }

      ControlContent {
        id: controlContent
        width: parent.width
        svc: root.svc
        i18n: i18n
        keyCatcher: keyCatcher
        onRequestClose: root.close()
      }
    }
  }
}
