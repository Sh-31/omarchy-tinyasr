import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons

// Shell-level singleton service for TinyASR: connects to tinyasr-dictate via
// `tinyasr-dictate watch` (0% idle CPU) and owns the single fullscreen RecordingOverlay
// so Edge Glow + Waveform Pill + Live Preview work whether TinyASR sits on the bar
// or inside the system tray drawer.
Item {
  id: svc

  property var shell: null
  property var settings: ({})
  property bool embedOverlay: true

  Translations { id: svcStrings; directory: Qt.resolvedUrl("i18n") }

  Loader {
    active: svc.embedOverlay
    sourceComponent: Component {
      RecordingOverlay {
        service: svc
        strings: svcStrings
      }
    }
  }

  // Live daemon state
  property string phase: "idle" // idle | recording | transcribing | done | error
  property bool connected: false
  property bool hasSuperwhisper: false
  property string langCode: "auto"
  property string langLabel: "Auto-detect"
  property string arDialect: "ar"
  property int beamWidth: 4
  property string indicatorStyle: "both" // both | pill | edgeGlow | off
  property string glowColorId: "aurora"  // aurora | theme | ocean | emerald | violet | amber
  property bool livePreview: true
  property bool soundsEnabled: true
  property string soundStyle: "simple"   // simple | classic | mechanical | off
  property int soundVolume: 100
  property bool duckEnabled: true
  property string playbackMode: "duck"   // duck | pause | mute | keep
  property bool autoPaste: true
  property bool smartSpacing: true
  property bool confirmPaste: true
  property bool autoLearn: false
  property bool restoreClipboard: true
  property bool historyEnabled: true
  property int autoUnloadMin: 0
  property bool modelsLoaded: true
  property int statsDictations: 0
  property int statsWords: 0
  property int statsTodayWords: 0
  property int statsStreak: 0
  property string selectedMic: "@DEFAULT_SOURCE@"
  property int vocabCount: 0
  property int replaceCount: 0
  property string lastText: ""
  property string lastLang: ""
  property int lastMs: 0
  property real lastDur: 0.0

  // Live recording feedback
  property real micLevel: 0.0
  property real recSec: 0.0
  property var waveBars: [0.10, 0.14, 0.18, 0.22, 0.26, 0.22, 0.18, 0.14, 0.10]
  property string previewText: ""
  property string previewLang: ""
  property bool overlayShown: false

  // Exponential backoff for reconnect when daemon is stopped (2.5s -> 30s)
  property int backoffMs: 2500

  // Dynamic lists loaded from the daemon
  property var langChoices: [
    { code: "auto", label: "Auto" },
    { code: "en", label: "English" }
  ]
  property var micList: [{ name: "@DEFAULT_SOURCE@", label: "System Default" }]
  property var historyList: []
  property var vocabList: []

  readonly property var indicatorChoices: [
    { id: "both", label: "Both" },
    { id: "pill", label: "Pill" },
    { id: "edgeGlow", label: "Edge Glow" },
    { id: "off", label: "Off" }
  ]

  readonly property var beamChoices: [
    { val: 4, label: "Beam 4 (Accurate)" },
    { val: 1, label: "Beam 1 (Fast)" }
  ]

  readonly property var glowColorChoices: [
    { id: "aurora", label: "Aurora", swatch: "#38bdf8" },
    { id: "theme", label: "Theme", swatch: "" },
    { id: "ocean", label: "Ocean", swatch: "#06b6d4" },
    { id: "emerald", label: "Emerald", swatch: "#10b981" },
    { id: "violet", label: "Violet", swatch: "#a78bfa" },
    { id: "amber", label: "Amber", swatch: "#f59e0b" }
  ]

  readonly property var playbackModeChoices: [
    { id: "duck", label: "Duck" },
    { id: "pause", label: "Pause" },
    { id: "mute", label: "Mute" },
    { id: "keep", label: "Off" }
  ]

  readonly property var soundStyleChoices: [
    { id: "simple", label: "Simple" },
    { id: "classic", label: "Classic" },
    { id: "mechanical", label: "Mechanical" },
    { id: "off", label: "Off" }
  ]

  readonly property var autoUnloadChoices: [
    { val: 0, label: "Off" },
    { val: 5, label: "5m" },
    { val: 10, label: "10m" },
    { val: 30, label: "30m" }
  ]

  signal historyUpdated()

  function isRtl(s) {
    return /[\u0590-\u05FF\u0600-\u06FF\u0750-\u077F\u08A0-\u08FF]/.test(String(s || ""))
  }

  function bidiText(s) {
    var txt = String(s || "")
    return isRtl(txt) ? "\u200F" + txt : txt
  }

  function tailPreview(s) {
    var txt = String(s || "").replace(/\s+/g, " ").trim()
    if (txt.length <= 110) return bidiText(txt)
    var cut = txt.slice(txt.length - 108)
    var sp = cut.indexOf(" ")
    if (sp > 0 && sp < 24) cut = cut.slice(sp + 1)
    return bidiText("…" + cut)
  }

  function shortBadge(code) {
    var c = String(code || "")
    if (c === "auto") return "AUTO"
    if (c === "ar-Levantine") return "LEV"
    if (c.indexOf("ar-") === 0) return c.slice(3).toUpperCase()
    return c.slice(0, 4).toUpperCase()
  }

  function formatSec(sec) {
    var s = Math.max(0, Math.floor(sec))
    var m = Math.floor(s / 60)
    var r = s % 60
    return m + ":" + (r < 10 ? "0" + r : String(r))
  }

  function paletteFor(id) {
    if (id === "theme") {
      return { a: Commons.Color.accent, b: Commons.Color.accent, c: Commons.Color.accent, d: Commons.Color.accent }
    }
    if (id === "ocean") {
      return { a: "#38bdf8", b: "#06b6d4", c: "#3b82f6", d: "#22d3ee" }
    }
    if (id === "emerald") {
      return { a: "#10b981", b: "#34d399", c: "#14b8a6", d: "#2dd4bf" }
    }
    if (id === "violet") {
      return { a: "#a78bfa", b: "#818cf8", c: "#c084fc", d: "#6366f1" }
    }
    if (id === "amber") {
      return { a: "#f59e0b", b: "#fbbf24", c: "#fb923c", d: "#eab308" }
    }
    return { a: "#38bdf8", b: "#818cf8", c: "#c084fc", d: "#2dd4bf" }
  }

  function exec(args) {
    Quickshell.execDetached(["tinyasr-dictate"].concat(args))
  }

  function ensureConnected() {
    if (!watcher.running) {
      reconnectTimer.stop()
      backoffMs = 2500
      watcher.running = true
    }
  }

  function toggleRecord() { exec(["toggle"]) }
  function cancelRecord() { exec(["cancel"]) }
  function setLang(code) {
    langCode = code
    exec(["lang", code])
  }
  function setBeam(b) {
    beamWidth = b
    exec(["beam", String(b)])
  }
  function setOption(key, val) {
    if (key === "indicator") indicatorStyle = String(val)
    else if (key === "glow_color") glowColorId = String(val)
    else if (key === "mic") selectedMic = String(val)
    else if (key === "live_preview") livePreview = (val === "on")
    else if (key === "sounds") soundsEnabled = (val === "on")
    else if (key === "sound_style") soundStyle = String(val)
    else if (key === "sound_volume") soundVolume = Number(val)
    else if (key === "duck") {
      duckEnabled = (val === "on")
      playbackMode = duckEnabled ? "duck" : "keep"
    } else if (key === "playback_mode") {
      playbackMode = String(val)
      duckEnabled = (playbackMode === "duck")
    } else if (key === "auto_paste") autoPaste = (val === "on")
    else if (key === "smart_spacing") smartSpacing = (val === "on")
    else if (key === "confirm_paste") confirmPaste = (val === "on")
    else if (key === "auto_learn") autoLearn = (val === "on")
    else if (key === "restore_clipboard") restoreClipboard = (val === "on")
    else if (key === "history_enabled") historyEnabled = (val === "on")
    else if (key === "auto_unload_min") autoUnloadMin = Number(val)
    exec(["set", key, String(val)])
  }
  function copyLast() {
    exec(["copy-last"])
  }
  function copyHistoryItem(index) {
    var idx = Math.max(0, Math.floor(Number(index)))
    exec(["history", "copy", String(idx)])
  }
  function retryHistoryItem(index) {
    var idx = Math.max(0, Math.floor(Number(index)))
    exec(["history", "retry", String(idx)])
  }
  function addVocab(phrase) {
    var t = String(phrase || "").trim()
    if (t.length === 0) return
    exec(["vocab", "add", t])
  }
  function removeVocab(phrase) {
    var t = String(phrase || "").trim()
    if (t.length === 0) return
    exec(["vocab", "remove", t])
  }
  function clearHistory() {
    exec(["history", "clear"])
    historyList = []
    lastText = ""
    previewText = ""
  }
  function startDaemon() {
    Quickshell.execDetached(["tinyasr-dictation-switch", "tinyasr"])
    backoffMs = 1000
    reconnectTimer.interval = 1000
    reconnectTimer.restart()
  }
  function switchToSuperwhisper() {
    Quickshell.execDetached(["tinyasr-dictation-switch", "superwhisper"])
  }

  function refreshLangs() {
    if (!connected || langsProc.running) return
    langsProc.buf = ""
    langsProc.running = true
  }

  function refreshMics() {
    if (!connected || micProc.running) return
    micProc.buf = ""
    micProc.running = true
  }

  function refreshHistory() {
    if (!connected || histProc.running) return
    histProc.buf = ""
    histProc.running = true
  }

  function refreshVocab() {
    if (!connected || vocabProc.running) return
    vocabProc.buf = ""
    vocabProc.running = true
  }

  onConnectedChanged: {
    if (connected) refreshLangs()
  }

  onVocabCountChanged: {
    if (connected) refreshVocab()
  }

  function handleEvent(rawLine) {
    var line = String(rawLine || "").trim()
    if (!line || line[0] !== "{") return
    try {
      var ev = JSON.parse(line)
      var wasConnected = connected
      connected = true
      backoffMs = 2500
      if (!wasConnected) refreshLangs()

      if (ev.type === "state") {
        var prevPhase = phase
        var nextPhase = String(ev.phase || "idle")
        if (ev.has_superwhisper !== undefined) hasSuperwhisper = Boolean(ev.has_superwhisper)
        langCode = String(ev.lang || "auto")
        langLabel = String(ev.lang_label || langCode)
        arDialect = String(ev.ar_dialect || "ar")
        beamWidth = Number(ev.beam || 4)
        indicatorStyle = String(ev.indicator || "both")
        if (ev.glow_color) glowColorId = String(ev.glow_color)
        livePreview = Boolean(ev.live_preview)
        soundsEnabled = Boolean(ev.sounds)
        if (ev.sound_style) soundStyle = String(ev.sound_style)
        if (ev.sound_volume !== undefined) soundVolume = Number(ev.sound_volume)
        duckEnabled = Boolean(ev.duck)
        if (ev.playback_mode) playbackMode = String(ev.playback_mode)
        autoPaste = Boolean(ev.auto_paste)
        if (ev.smart_spacing !== undefined) smartSpacing = Boolean(ev.smart_spacing)
        if (ev.confirm_paste !== undefined) confirmPaste = Boolean(ev.confirm_paste)
        if (ev.auto_learn !== undefined) autoLearn = Boolean(ev.auto_learn)
        restoreClipboard = Boolean(ev.restore_clipboard)
        historyEnabled = Boolean(ev.history_enabled)
        if (ev.auto_unload_min !== undefined) autoUnloadMin = Number(ev.auto_unload_min)
        if (ev.models_loaded !== undefined) modelsLoaded = Boolean(ev.models_loaded)
        if (ev.stats_dictations !== undefined) statsDictations = Number(ev.stats_dictations)
        if (ev.stats_words !== undefined) statsWords = Number(ev.stats_words)
        if (ev.stats_today_words !== undefined) statsTodayWords = Number(ev.stats_today_words)
        if (ev.stats_streak !== undefined) statsStreak = Number(ev.stats_streak)
        selectedMic = String(ev.mic || "@DEFAULT_SOURCE@")
        vocabCount = Number(ev.vocab_count || 0)
        replaceCount = Number(ev.replace_count || 0)
        if (ev.last_text !== undefined) lastText = String(ev.last_text)
        if (ev.last_lang !== undefined) lastLang = String(ev.last_lang)
        if (ev.last_ms !== undefined) lastMs = Number(ev.last_ms)
        if (ev.last_dur !== undefined) lastDur = Number(ev.last_dur)

        if (nextPhase === "recording") {
          doneHideTimer.stop()
          phase = "recording"
          if (prevPhase !== "recording") {
            previewText = ""
            previewLang = langCode === "auto" ? "" : langCode
            recSec = 0
            micLevel = 0.08
          }
          overlayShown = indicatorStyle !== "off"
        } else if (nextPhase === "transcribing") {
          doneHideTimer.stop()
          phase = "transcribing"
          micLevel = 0.25
          overlayShown = indicatorStyle !== "off"
        } else if (nextPhase === "done") {
          phase = "done"
          micLevel = 0.0
          previewText = lastText
          previewLang = lastLang
          if (indicatorStyle !== "off") {
            overlayShown = true
            doneHideTimer.restart()
          }
          historyUpdated()
        } else {
          if (!historyEnabled) {
            previewText = ""
            previewLang = ""
          }
          if (!doneHideTimer.running) {
            phase = nextPhase
            overlayShown = false
            micLevel = 0.0
          }
        }
      } else if (ev.type === "level") {
        micLevel = Math.max(0.0, Math.min(1.0, Number(ev.rms || 0)))
        recSec = Number(ev.sec || 0)
        if (ev.bars && ev.bars.length === 9) {
          waveBars = ev.bars
        }
      } else if (ev.type === "preview") {
        previewText = String(ev.text || "")
        previewLang = String(ev.lang || "")
      }
    } catch (e) {}
  }

  Timer {
    id: doneHideTimer
    interval: 1700
    repeat: false
    onTriggered: {
      if (svc.phase !== "recording" && svc.phase !== "transcribing") {
        svc.overlayShown = false
        svc.phase = "idle"
      }
    }
  }

  Timer {
    id: reconnectTimer
    interval: svc.backoffMs
    repeat: false
    onTriggered: {
      if (!watcher.running) watcher.running = true
    }
  }

  Process {
    id: watcher
    command: ["tinyasr-dictate", "watch"]
    running: true
    stdout: SplitParser {
      onRead: data => svc.handleEvent(data)
    }
    onExited: {
      svc.connected = false
      if (svc.phase === "recording" || svc.phase === "transcribing") {
        svc.phase = "idle"
        svc.overlayShown = false
      }
      reconnectTimer.interval = svc.backoffMs
      svc.backoffMs = Math.min(30000, svc.backoffMs * 2)
      reconnectTimer.restart()
    }
  }

  Process {
    id: langsProc
    property string buf: ""
    command: ["tinyasr-dictate", "langs"]
    running: false
    stdout: SplitParser {
      onRead: data => { if (langsProc.buf.length < 262144) langsProc.buf += data }
    }
    onExited: {
      try {
        var parsed = JSON.parse(langsProc.buf.trim())
        if (Array.isArray(parsed) && parsed.length > 0) svc.langChoices = parsed
      } catch (e) {}
      langsProc.buf = ""
    }
  }

  Process {
    id: micProc
    property string buf: ""
    command: ["tinyasr-dictate", "mics"]
    running: false
    stdout: SplitParser {
      onRead: data => { if (micProc.buf.length < 262144) micProc.buf += data }
    }
    onExited: {
      try {
        var parsed = JSON.parse(micProc.buf.trim())
        if (Array.isArray(parsed) && parsed.length > 0) svc.micList = parsed
      } catch (e) {}
      micProc.buf = ""
    }
  }

  Process {
    id: histProc
    property string buf: ""
    command: ["tinyasr-dictate", "history", "list", "20"]
    running: false
    stdout: SplitParser {
      onRead: data => { if (histProc.buf.length < 262144) histProc.buf += data }
    }
    onExited: {
      try {
        var parsed = JSON.parse(histProc.buf.trim())
        if (Array.isArray(parsed)) svc.historyList = parsed
      } catch (e) {}
      histProc.buf = ""
    }
  }

  Process {
    id: vocabProc
    property string buf: ""
    command: ["tinyasr-dictate", "vocab", "list"]
    running: false
    stdout: SplitParser {
      onRead: data => { if (vocabProc.buf.length < 262144) vocabProc.buf += data }
    }
    onExited: {
      try {
        var parsed = JSON.parse(vocabProc.buf.trim())
        if (Array.isArray(parsed)) svc.vocabList = parsed
      } catch (e) {}
      vocabProc.buf = ""
    }
  }
}
