import QtQuick
import Quickshell
import Quickshell.Wayland
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Click-through fullscreen recording overlay: multi-color edge glow + animated waveform pill
// with real-time streaming preview. Keeps mapped until fade-out completes, never steals focus.
OverlayWindow {
  id: overlay

  required property var service
  required property var strings

  readonly property bool wantVisible: service.overlayShown && service.indicatorStyle !== "off"
  readonly property bool visualActive: overlay.contentRevealed && overlay.wantVisible

  shown: wantVisible || glowRoot.opacity > 0.01 || pill.opacity > 0.01
  shownKeyboardFocus: WlrKeyboardFocus.None
  WlrLayershell.namespace: "tinyasr-overlay"
  mask: Region {}

  readonly property bool showGlow: service.indicatorStyle === "both" || service.indicatorStyle === "edgeGlow"
  readonly property bool showPill: service.indicatorStyle === "both" || service.indicatorStyle === "pill"
  readonly property bool animationsEnabled: Style.duration(65) > 0
  readonly property var pal: service.paletteFor(service.glowColorId)
  readonly property color doneAccent: service.glowColorId === "theme" ? Commons.Color.accent : "#10b981"
  readonly property color edgeTopColor: service.phase === "done" ? doneAccent : pal.a
  readonly property color edgeRightColor: service.phase === "done" ? (service.glowColorId === "theme" ? Commons.Color.accent : "#34d399") : pal.b
  readonly property color edgeBottomColor: service.phase === "done" ? (service.glowColorId === "theme" ? Commons.Color.popups.border : "#14b8a6") : pal.c
  readonly property color edgeLeftColor: service.phase === "done" ? (service.glowColorId === "theme" ? Commons.Color.popups.border : "#2dd4bf") : pal.d
  readonly property color pillAccent: service.phase === "done"
    ? doneAccent
    : (service.phase === "transcribing" ? pal.b : pal.a)
  readonly property real glowStrength: service.phase === "recording"
    ? (0.26 + service.micLevel * 0.42)
    : service.phase === "transcribing" ? 0.34 : 0.24
  readonly property int glowDepth: Math.round(Style.space(service.phase === "recording" ? (26 + service.micLevel * 32) : 28))

  Item {
    id: glowRoot
    anchors.fill: parent
    visible: overlay.showGlow
    opacity: overlay.visualActive ? 1 : 0
    Behavior on opacity { NumberAnimation { duration: Style.duration(overlay.visualActive ? 180 : 120); easing.type: Easing.OutCubic } }

    Rectangle {
      anchors { top: parent.top; left: parent.left; right: parent.right }
      height: overlay.glowDepth
      Behavior on height { NumberAnimation { duration: Style.duration(90); easing.type: Easing.OutCubic } }
      gradient: Gradient {
        GradientStop { position: 0.0; color: Util.alpha(overlay.edgeTopColor, overlay.glowStrength) }
        GradientStop { position: 1.0; color: "transparent" }
      }
    }
    Rectangle {
      anchors { bottom: parent.bottom; left: parent.left; right: parent.right }
      height: overlay.glowDepth
      Behavior on height { NumberAnimation { duration: Style.duration(90); easing.type: Easing.OutCubic } }
      gradient: Gradient {
        GradientStop { position: 0.0; color: "transparent" }
        GradientStop { position: 1.0; color: Util.alpha(overlay.edgeBottomColor, overlay.glowStrength) }
      }
    }
    Rectangle {
      anchors { top: parent.top; bottom: parent.bottom; left: parent.left }
      width: overlay.glowDepth
      Behavior on width { NumberAnimation { duration: Style.duration(90); easing.type: Easing.OutCubic } }
      gradient: Gradient {
        orientation: Gradient.Horizontal
        GradientStop { position: 0.0; color: Util.alpha(overlay.edgeLeftColor, overlay.glowStrength) }
        GradientStop { position: 1.0; color: "transparent" }
      }
    }
    Rectangle {
      anchors { top: parent.top; bottom: parent.bottom; right: parent.right }
      width: overlay.glowDepth
      Behavior on width { NumberAnimation { duration: Style.duration(90); easing.type: Easing.OutCubic } }
      gradient: Gradient {
        orientation: Gradient.Horizontal
        GradientStop { position: 0.0; color: "transparent" }
        GradientStop { position: 1.0; color: Util.alpha(overlay.edgeRightColor, overlay.glowStrength) }
      }
    }
  }

  TextMetrics {
    id: previewMetrics
    font.family: Style.font.family
    font.pixelSize: Style.font.body
    text: service.tailPreview(service.previewText)
  }

  BorderSurface {
    id: pill
    visible: overlay.showPill
    anchors.horizontalCenter: parent.horizontalCenter
    anchors.bottom: parent.bottom
    anchors.bottomMargin: Style.space(52)
    width: Math.max(Style.space(220), Math.min(Style.space(540), pillContent.width + Style.space(32)))
    height: pillContent.implicitHeight + Style.space(20)
    color: Util.alpha(Commons.Color.popups.background, 0.96)
    borderSpec: Border.surfaceSpec("popups", "border", overlay.pillAccent, Math.max(1, Style.space(2)))
    radius: Style.cornerRadius
    opacity: overlay.visualActive ? 1 : 0
    scale: overlay.visualActive ? 1 : 0.96
    Behavior on opacity { NumberAnimation { duration: Style.duration(overlay.visualActive ? 180 : 120); easing.type: Easing.OutCubic } }
    Behavior on scale {
      NumberAnimation {
        duration: Style.duration(overlay.visualActive ? 180 : 120)
        easing.type: Easing.Bezier
        easing.bezierCurve: Style.easeOut
      }
    }

    Column {
      id: pillContent
      anchors.centerIn: parent
      width: Math.min(
        Style.space(508),
        Math.max(topRow.implicitWidth, previewLabel.visible ? Math.ceil(previewMetrics.advanceWidth) + Style.space(8) : 0)
      )
      spacing: Style.space(8)

      Row {
        id: topRow
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: Style.space(12)

        Rectangle {
          width: Style.space(9)
          height: Style.space(9)
          radius: width / 2
          anchors.verticalCenter: parent.verticalCenter
          color: overlay.pillAccent
          opacity: service.phase === "recording" ? (0.55 + service.micLevel * 0.45) : 1.0
        }

        Text {
          textFormat: Text.PlainText
          anchors.verticalCenter: parent.verticalCenter
          text: service.shortBadge(service.previewLang !== "" ? service.previewLang : service.langCode)
          color: overlay.pillAccent
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          font.bold: true
        }

        Row {
          anchors.verticalCenter: parent.verticalCenter
          spacing: Style.space(3)
          height: Style.space(24)

          Repeater {
            model: 9
            Rectangle {
              required property int index
              width: Style.space(3)
              radius: width / 2
              anchors.verticalCenter: parent.verticalCenter
              height: {
                if (service.phase === "recording") {
                  var v = (service.waveBars && index < service.waveBars.length) ? Number(service.waveBars[index]) : 0.12
                  return Math.max(Style.space(4), Math.round(Style.space(24) * v))
                }
                if (service.phase === "transcribing") return Style.space(10)
                return Style.space(5)
              }
              color: {
                if (service.phase === "done") return overlay.doneAccent
                var colors = [overlay.pal.d, overlay.pal.d, overlay.pal.a, overlay.pal.a, overlay.pal.b, overlay.pal.b, overlay.pal.c, overlay.pal.c, overlay.pal.b]
                return colors[index % colors.length]
              }
              Behavior on height {
                enabled: overlay.animationsEnabled
                NumberAnimation { duration: Style.duration(65); easing.type: Easing.OutCubic }
              }
            }
          }
        }

        Text {
          textFormat: Text.PlainText
          anchors.verticalCenter: parent.verticalCenter
          text: service.phase === "recording"
            ? service.formatSec(service.recSec)
            : service.phase === "transcribing"
              ? strings.t("status.transcribing")
              : strings.t("status.done") + (service.lastMs > 0 ? " · " + service.lastMs + " ms" : "")
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
        }
      }

      Text {
        id: previewLabel
        visible: service.previewText !== "" && (service.livePreview || service.phase === "done")
        width: pillContent.width
        textFormat: Text.PlainText
        text: service.tailPreview(service.previewText)
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        wrapMode: Text.WordWrap
        maximumLineCount: 2
        elide: Text.ElideRight
        horizontalAlignment: service.isRtl(service.previewText) ? Text.AlignRight : Text.AlignHCenter
      }
    }
  }
}
