import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Shared 3-tab TinyASR control surface (Dictate / Settings / History) used by both
// the standalone panel (`ControlOverlay.qml`) and the optional bar widget (`Panel.qml`).
Column {
  id: content

  required property var svc
  required property var i18n
  property var keyCatcher: null
  property string activeTab: "dictate"
  property string copiedNotice: ""
  property color fg: Commons.Color.popups.text
  property color accent: Commons.Color.accent

  readonly property bool inputFocused: vocabInput.activeFocus

  signal requestClose()

  spacing: Style.space(10)

  Timer {
    id: copiedClearTimer
    interval: 1500
    repeat: false
    onTriggered: content.copiedNotice = ""
  }

  onActiveTabChanged: {
    if (!svc) return
    if (activeTab === "history") svc.refreshHistory()
    if (activeTab === "settings") svc.refreshVocab()
  }

  PanelHero {
    width: parent.width
    foreground: content.fg
    title: i18n.t("title")
    meta: (svc && svc.connected)
      ? i18n.t("subtitle").arg(String(svc.beamWidth))
      : i18n.t("subtitle.offline")
    iconComponent: Component {
      Text {
        textFormat: Text.PlainText
        text: (svc && svc.phase === "recording") ? "\u{F036E}" : "\u{F036C}"
        color: (svc && svc.phase === "recording") ? svc.paletteFor(svc.glowColorId).a : content.accent
        font.family: Style.font.family
        font.pixelSize: Style.font.display
      }
    }
  }

  RowLayout {
    width: parent.width
    spacing: Style.space(6)
    Repeater {
      model: [
        { value: "dictate", label: i18n.t("tab.dictate") },
        { value: "settings", label: i18n.t("tab.settings") },
        { value: "history", label: i18n.t("tab.history") }
      ]
      Button {
        required property var modelData
        Layout.fillWidth: true
        foreground: content.fg
        accent: content.accent
        bordered: true
        selected: content.activeTab === modelData.value
        text: modelData.label
        onClicked: content.activeTab = modelData.value
      }
    }
  }

  PanelSeparator {
    width: parent.width
    foreground: content.fg
  }

  // ===== TAB 1: DICTATE =====
  Flickable {
    visible: content.activeTab === "dictate"
    width: parent.width
    height: Math.min(Style.space(440), dictateCol.implicitHeight + Style.space(4))
    contentWidth: width
    contentHeight: dictateCol.implicitHeight + Style.space(4)
    flickableDirection: Flickable.VerticalFlick
    interactive: contentHeight > height
    clip: true
    boundsBehavior: Flickable.StopAtBounds
    ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

    Column {
      id: dictateCol
      anchors { left: parent.left; right: parent.right; leftMargin: Style.space(2); rightMargin: Style.space(2) }
      spacing: Style.space(10)

      RowLayout {
        width: parent.width
        spacing: Style.space(6)

        Button {
          Layout.fillWidth: true
          foreground: content.fg
          accent: content.accent
          bordered: true
          selected: true
          text: (!svc || !svc.connected)
            ? i18n.t("btn.startDaemon")
            : svc.phase === "recording"
              ? i18n.t("btn.stop").arg(svc.formatSec(svc.recSec))
              : i18n.t("btn.record")
          onClicked: {
            if (!svc) return
            if (!svc.connected) svc.startDaemon()
            else svc.toggleRecord()
          }
        }

        Button {
          visible: !!svc && svc.connected && svc.phase === "recording"
          foreground: content.fg
          accent: content.accent
          bordered: true
          text: i18n.t("btn.cancel")
          onClicked: if (svc) svc.cancelRecord()
        }
      }

      BorderSurface {
        visible: !!svc && svc.lastText !== ""
        width: parent.width
        height: lastCol.implicitHeight + Style.space(14)
        radius: Style.cornerRadius
        color: Util.alpha(content.fg, 0.05)
        borderSpec: Border.localOrSurfaceSpec("popups", "border", Util.alpha(content.fg, 0.14), Util.alpha(content.fg, 0.14), 1)

        Column {
          id: lastCol
          anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; margins: Style.space(8) }
          spacing: Style.space(3)
          Text {
            width: parent.width
            textFormat: Text.PlainText
            text: content.copiedNotice !== ""
              ? content.copiedNotice
              : (svc ? i18n.t("last.header").arg(svc.lastLang).arg(String(svc.lastMs)) : "")
            color: content.accent
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            font.bold: true
          }
          Text {
            width: parent.width
            textFormat: Text.PlainText
            text: svc ? svc.bidiText(svc.lastText) : ""
            color: content.fg
            font.family: Style.font.family
            font.pixelSize: Style.font.body
            wrapMode: Text.WordWrap
            maximumLineCount: 2
            elide: Text.ElideRight
            horizontalAlignment: (svc && svc.isRtl(svc.lastText)) ? Text.AlignRight : Text.AlignLeft
          }
        }
        MouseArea {
          anchors.fill: parent
          cursorShape: Qt.PointingHandCursor
          onClicked: {
            if (!svc) return
            svc.copyLast()
            content.copiedNotice = i18n.t("copied")
            copiedClearTimer.restart()
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.language")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.langChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.langCode === modelData.code
            text: modelData.label
            onClicked: if (svc) svc.setLang(modelData.code)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.mic")
      }

      Column {
        width: parent.width
        spacing: Style.space(4)
        Repeater {
          model: svc ? svc.micList : []
          Button {
            required property var modelData
            width: parent.width
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.selectedMic === modelData.name
            text: (svc && svc.selectedMic === modelData.name ? "● " : "○ ")
              + (Boolean(modelData.favorite) ? "★ " : "")
              + String(modelData.label || modelData.name)
              + (Boolean(modelData.switches_profile) ? "  [BT·HFP]" : "")
            onClicked: if (svc) svc.setOption("mic", modelData.name)
          }
        }
      }
    }
  }

  // ===== TAB 2: SETTINGS =====
  Flickable {
    visible: content.activeTab === "settings"
    width: parent.width
    height: Math.min(Style.space(440), settingsCol.implicitHeight + Style.space(4))
    contentWidth: width
    contentHeight: settingsCol.implicitHeight + Style.space(4)
    flickableDirection: Flickable.VerticalFlick
    interactive: contentHeight > height
    clip: true
    boundsBehavior: Flickable.StopAtBounds
    ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

    Column {
      id: settingsCol
      anchors { left: parent.left; right: parent.right; leftMargin: Style.space(2); rightMargin: Style.space(2) }
      spacing: Style.space(8)

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.indicator")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.indicatorChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.indicatorStyle === modelData.id
            text: modelData.label
            onClicked: if (svc) svc.setOption("indicator", modelData.id)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.glowColor")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.glowColorChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.glowColorId === modelData.id
            text: modelData.label
            onClicked: if (svc) svc.setOption("glow_color", modelData.id)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.beam")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.beamChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.beamWidth === modelData.val
            text: modelData.label
            onClicked: if (svc) svc.setBeam(modelData.val)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.playback")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.playbackModeChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.playbackMode === modelData.id
            text: modelData.label
            onClicked: if (svc) svc.setOption("playback_mode", modelData.id)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.soundStyle")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.soundStyleChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.soundStyle === modelData.id
            text: modelData.label
            onClicked: if (svc) svc.setOption("sound_style", modelData.id)
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.autoUnload")
      }

      Flow {
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.autoUnloadChoices : []
          Button {
            required property var modelData
            foreground: content.fg
            accent: content.accent
            bordered: true
            selected: !!svc && svc.autoUnloadMin === modelData.val
            text: modelData.label
            onClicked: if (svc) svc.setOption("auto_unload_min", String(modelData.val))
          }
        }
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.options")
      }

      Column {
        width: parent.width
        spacing: Style.space(4)
        Repeater {
          model: svc ? [
            { key: "live_preview", label: i18n.t("opt.livePreview"), on: svc.livePreview },
            { key: "sounds", label: i18n.t("opt.sounds"), on: svc.soundsEnabled },
            { key: "smart_spacing", label: i18n.t("opt.smartSpacing"), on: svc.smartSpacing },
            { key: "confirm_paste", label: i18n.t("opt.confirmPaste"), on: svc.confirmPaste },
            { key: "auto_learn", label: i18n.t("opt.autoLearn"), on: svc.autoLearn },
            { key: "auto_paste", label: i18n.t("opt.autoPaste"), on: svc.autoPaste },
            { key: "restore_clipboard", label: i18n.t("opt.restoreClip"), on: svc.restoreClipboard },
            { key: "history_enabled", label: i18n.t("opt.history"), on: svc.historyEnabled }
          ] : []
          Rectangle {
            id: optRow
            required property var modelData
            width: parent.width
            implicitHeight: Math.max(Style.space(34), optSwitch.implicitHeight)
            height: implicitHeight
            radius: Style.cornerRadius
            color: optRow.activeFocus ? Util.alpha(content.accent, 0.10) : "transparent"
            border.width: optRow.activeFocus ? 1 : 0
            border.color: Util.alpha(content.accent, 0.55)
            activeFocusOnTab: true
            Accessible.role: Accessible.CheckBox
            Accessible.name: modelData.label
            Accessible.checked: Boolean(modelData.on)

            function toggleOption() {
              if (svc) svc.setOption(modelData.key, modelData.on ? "off" : "on")
            }

            Keys.onSpacePressed: function(event) {
              optRow.toggleOption()
              event.accepted = true
            }
            Keys.onReturnPressed: function(event) {
              optRow.toggleOption()
              event.accepted = true
            }

            RowLayout {
              anchors.fill: parent
              anchors.leftMargin: Style.space(4)
              anchors.rightMargin: Style.space(4)
              spacing: Style.space(8)

              Item {
                Layout.fillWidth: true
                Layout.fillHeight: true

                Text {
                  anchors.verticalCenter: parent.verticalCenter
                  width: parent.width
                  textFormat: Text.PlainText
                  text: modelData.label
                  color: content.fg
                  font.family: Style.font.family
                  font.pixelSize: Style.font.body
                  elide: Text.ElideRight
                }

                MouseArea {
                  anchors.fill: parent
                  cursorShape: Qt.PointingHandCursor
                  onClicked: optRow.toggleOption()
                }
              }

              ToggleSwitch {
                id: optSwitch
                foreground: content.fg
                accent: content.accent
                checked: modelData.on
                onToggled: optRow.toggleOption()
              }
            }
          }
        }
      }

      PanelSeparator {
        width: parent.width
        foreground: content.fg
      }

      PanelSectionHeader {
        foreground: content.fg
        text: i18n.t("section.vocab") + " (" + (svc ? svc.vocabCount : 0) + ")"
      }

      RowLayout {
        width: parent.width
        spacing: Style.space(6)

        TextField {
          id: vocabInput
          Layout.fillWidth: true
          foreground: content.fg
          accent: content.accent
          placeholderText: i18n.t("vocab.placeholder")
          Keys.onEscapePressed: function(ev) {
            if (content.keyCatcher) content.keyCatcher.forceActiveFocus()
            ev.accepted = true
          }
          onAccepted: {
            if (svc && text.trim() !== "") {
              svc.addVocab(text.trim())
              text = ""
            }
          }
        }

        Button {
          foreground: content.fg
          accent: content.accent
          bordered: true
          selected: true
          text: i18n.t("btn.add")
          onClicked: {
            if (svc && vocabInput.text.trim() !== "") {
              svc.addVocab(vocabInput.text.trim())
              vocabInput.text = ""
            }
          }
        }
      }

      Flow {
        visible: !!svc && svc.vocabList.length > 0
        width: parent.width
        spacing: Style.space(5)
        Repeater {
          model: svc ? svc.vocabList : []
          BorderSurface {
            required property string modelData
            width: chipRow.implicitWidth + Style.space(16)
            height: Style.space(26)
            radius: Style.cornerRadius
            color: Util.alpha(content.fg, 0.08)
            borderSpec: Border.localOrSurfaceSpec("popups", "border", Util.alpha(content.fg, 0.16), Util.alpha(content.fg, 0.16), 1)

            Row {
              id: chipRow
              anchors.centerIn: parent
              spacing: Style.space(6)
              Text {
                textFormat: Text.PlainText
                text: svc ? svc.bidiText(modelData) : modelData
                color: content.fg
                font.family: Style.font.family
                font.pixelSize: Style.font.caption
              }
              Text {
                textFormat: Text.PlainText
                text: "×"
                color: Util.alpha(content.fg, 0.65)
                font.family: Style.font.family
                font.pixelSize: Style.font.caption
                font.bold: true
              }
            }
            MouseArea {
              anchors.fill: parent
              cursorShape: Qt.PointingHandCursor
              onClicked: if (svc) svc.removeVocab(modelData)
            }
          }
        }
      }

      PanelSeparator {
        visible: !!svc && (svc.hasSuperwhisper || !svc.connected)
        width: parent.width
        foreground: content.fg
      }

      PanelSectionHeader {
        visible: !!svc && (svc.hasSuperwhisper || !svc.connected)
        foreground: content.fg
        text: i18n.t("section.backend")
      }

      Button {
        visible: !!svc && (svc.hasSuperwhisper || !svc.connected)
        width: parent.width
        foreground: content.fg
        accent: content.accent
        bordered: true
        text: (svc && svc.connected) ? i18n.t("btn.switchSw") : i18n.t("btn.startDaemon")
        onClicked: {
          if (!svc) return
          if (svc.connected) {
            content.requestClose()
            svc.switchToSuperwhisper()
          } else {
            svc.startDaemon()
          }
        }
      }
    }
  }

  // ===== TAB 3: HISTORY =====
  Column {
    visible: content.activeTab === "history"
    width: parent.width
    spacing: Style.space(8)

    RowLayout {
      width: parent.width
      PanelSectionHeader {
        Layout.fillWidth: true
        foreground: content.fg
        text: content.copiedNotice !== ""
          ? content.copiedNotice
          : i18n.t("history.count").arg(String(svc ? svc.historyList.length : 0))
      }
      Button {
        visible: !!svc && svc.historyList.length > 0
        foreground: content.fg
        accent: content.accent
        bordered: true
        text: i18n.t("btn.clear")
        onClicked: if (svc) svc.clearHistory()
      }
    }

    Text {
      visible: !!svc && svc.statsDictations > 0
      width: parent.width
      textFormat: Text.PlainText
      text: svc
        ? i18n.t("stats.summary")
            .arg(String(svc.statsDictations))
            .arg(String(svc.statsWords))
            .arg(String(svc.statsStreak))
        : ""
      color: Util.alpha(content.fg, 0.65)
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
    }

    Text {
      visible: !svc || svc.historyList.length === 0
      width: parent.width
      textFormat: Text.PlainText
      text: i18n.t("history.empty")
      color: Util.alpha(content.fg, 0.55)
      font.family: Style.font.family
      font.pixelSize: Style.font.body
    }

    Flickable {
      visible: !!svc && svc.historyList.length > 0
      width: parent.width
      height: Math.min(Style.space(380), histCol.implicitHeight + Style.space(4))
      contentWidth: width
      contentHeight: histCol.implicitHeight + Style.space(4)
      flickableDirection: Flickable.VerticalFlick
      interactive: contentHeight > height
      clip: true
      boundsBehavior: Flickable.StopAtBounds
      ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

      Column {
        id: histCol
        anchors { left: parent.left; right: parent.right; leftMargin: Style.space(2); rightMargin: Style.space(2) }
        spacing: Style.space(6)
        Repeater {
          model: svc ? svc.historyList : []
          BorderSurface {
            required property var modelData
            required property int index
            width: parent.width
            height: entryCol.implicitHeight + Style.space(14)
            radius: Style.cornerRadius
            color: Util.alpha(content.fg, 0.05)
            borderSpec: Border.localOrSurfaceSpec("popups", "border", Util.alpha(content.fg, 0.14), Util.alpha(content.fg, 0.14), 1)

            Column {
              id: entryCol
              anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; margins: Style.space(8) }
              spacing: Style.space(2)
              RowLayout {
                width: parent.width
                spacing: Style.space(6)
                Text {
                  Layout.fillWidth: true
                  textFormat: Text.PlainText
                  text: Boolean(modelData.failed)
                    ? i18n.t("history.failed")
                    : ((svc ? svc.shortBadge(String(modelData.lang || "")) : "") + " · " + Number(modelData.ms || 0) + " ms")
                  color: Boolean(modelData.failed) ? "#f87171" : content.accent
                  font.family: Style.font.family
                  font.pixelSize: Style.font.caption
                  font.bold: true
                }
                Button {
                  visible: Boolean(modelData.failed)
                  foreground: content.fg
                  accent: content.accent
                  bordered: true
                  text: i18n.t("btn.retry")
                  onClicked: {
                    if (!svc) return
                    svc.retryHistoryItem(index)
                    svc.refreshHistory()
                  }
                }
              }
              Text {
                width: parent.width
                textFormat: Text.PlainText
                text: Boolean(modelData.failed)
                  ? String(modelData.error || i18n.t("history.failed"))
                  : (svc ? svc.bidiText(String(modelData.text || "")) : String(modelData.text || ""))
                color: content.fg
                font.family: Style.font.family
                font.pixelSize: Style.font.body
                wrapMode: Text.WordWrap
                maximumLineCount: 3
                elide: Text.ElideRight
                horizontalAlignment: (!Boolean(modelData.failed) && svc && svc.isRtl(String(modelData.text || ""))) ? Text.AlignRight : Text.AlignLeft
              }
            }
            MouseArea {
              anchors.fill: parent
              enabled: !Boolean(modelData.failed)
              cursorShape: Qt.PointingHandCursor
              onClicked: {
                if (!svc) return
                svc.copyHistoryItem(index)
                content.copiedNotice = i18n.t("copied")
                copiedClearTimer.restart()
              }
            }
          }
        }
      }
    }
  }
}
