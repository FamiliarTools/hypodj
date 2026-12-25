// djq's window. Chrome (tool bar, tabs, lists, dialogs, fields) is stock Qt Quick
// Controls in whatever style the host chose - djq never sets a style, a palette or
// an accent. The one HypoDJ-owned surface is the instrument, whose colours come
// from the backend (hypodj_style::qt) and never from the palette.
import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import tech.familiartools.hypodj

ApplicationWindow {
    id: win
    title: "HypoDJ"
    width: Number(backend.env("DJQ_WIDTH")) || 920
    height: 760
    minimumWidth: 360
    minimumHeight: 294
    visible: true

    readonly property bool narrow: width < 600
    readonly property var nowv: backend.now ? JSON.parse(backend.now) : ({ "title": "Connecting", "artist": "", "album": "", "held": "", "playing": false, "verb": "play", "volume": -1, "upNext": [], "status": { "label": "Connecting", "problem": false, "details": "", "icon": "" }, "banner": "", "down": false })
    readonly property var inst: backend.instrument ? JSON.parse(backend.instrument) : null
    readonly property var albumsv: backend.albums ? JSON.parse(backend.albums) : ({ "rows": [], "note": "Loading albums" })
    readonly property var albumv: backend.album ? JSON.parse(backend.album) : ({ "title": "", "uri": "", "rows": [] })
    readonly property var artistsv: backend.artists ? JSON.parse(backend.artists) : ({ "rows": [], "note": "Loading artists" })
    readonly property var artistv: backend.artist ? JSON.parse(backend.artist) : ({ "name": "", "uri": "", "rows": [] })
    // The tab order; Search is looked up by name so a new tab cannot misroute it.
    readonly property var tabNames: ["Playing", "Albums", "Artists", "Search"]
    readonly property int searchTab: tabNames.indexOf("Search")
    readonly property var searchv: backend.search ? JSON.parse(backend.search) : null
    // Support and feedback words, all from hypodj_client's copy module.
    readonly property var words: backend.words ? JSON.parse(backend.words) : ({})
    // First-run setup (hypodj-setup's words, verbatim), or null when not needed.
    readonly property var setupv: backend.setup ? JSON.parse(backend.setup) : null
    // What may leave this machine (hypodj_app::egress, every word hypodj-setup's).
    readonly property var egressv: backend.egress ? JSON.parse(backend.egress) : null
    // The room's lightness, read from the colour the host style actually paints the
    // window with (Fusion and Breeze take it from the palette; Material sets it from
    // its own theme without touching the palette): the instrument follows it.
    readonly property color roomColor: win.color
    readonly property bool roomDark: roomColor.hslLightness < 0.5
    onRoomDarkChanged: backend.setRoom(roomDark, false)

    // The stack an album request came from, recorded when it is sent: the reply
    // lands there even if the tab changed while it was in flight.
    property var albumStack: albumsStack
    function openAlbumIn(st, uri, title) { win.albumStack = st; backend.openAlbum(uri, title) }

    Backend {
        id: backend
        onShowPlaying: tabs.currentIndex = 0
        onSaid: replyCard.visible = true
        // An opened album lands in the tab it was opened from, as its own page: each
        // pushed page keeps the listing it was opened with.
        onAlbumOpened: {
            const st = win.albumStack
            if (st.currentItem && st.currentItem.objectName === "albumPage") st.replace(albumPage, { "v": win.albumv })
            else st.push(albumPage, { "v": win.albumv })
        }
        onArtistOpened: {
            // The artist level is depth 2: anything above it (an album opened from
            // the previous artist) gives way, then the new artist takes its place.
            const st = artistsStack
            if (st.depth >= 2) {
                st.pop(st.get(1))
                st.replace(artistPage, { "v": win.artistv })
            } else st.push(artistPage, { "v": win.artistv })
        }
        onFeedbackReady: (context, journal) => feedbackDialog.begin(context, journal)
        onSetupConnected: { setupDialog.close(); backend.start(win); proof.begin() }
        // A new snapshot may be the resting moment the mention waits for.
        onNowChanged: win.considerMention()
    }

    // The one unasked mention: only when stopped with nothing left, after a
    // minute open, never over a focused text field. The 60 s floor can pass with
    // no snapshot arriving, so look again now and then.
    function considerMention() {
        const f = win.activeFocusItem
        backend.considerMention(!!f && (f instanceof TextField || f instanceof TextArea))
    }
    Timer { interval: 10000; repeat: true; running: true; onTriggered: win.considerMention() }
    // The announcement row's clock: the countdown ticks on this app's own clock.
    Timer { interval: 250; repeat: true; running: true; onTriggered: backend.announceTick() }
    readonly property var announcev: backend.announcements ? JSON.parse(backend.announcements) : []
    function openFeedback() { backend.requestFeedback(win.width + "x" + win.height) }

    Component.onCompleted: {
        backend.setRoom(roomDark, false)
        // First run (no daemon, no config): the setup dialog first; the player
        // starts once the daemon answers after the write.
        if (backend.setupNeeded(win)) {
            setupDialog.open()
            setupProof.begin()
        } else {
            backend.start(win)
            proof.begin()
        }
    }

    header: ToolBar {
        // The hamburger menu: support and feedback above About.
        ToolButton {
            id: menuButton
            text: "☰"
            Accessible.name: "Main Menu"
            ToolTip.visible: hovered
            ToolTip.text: "Main Menu"
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            z: 1
            onClicked: mainMenu.open()
            Menu {
                id: mainMenu
                y: menuButton.height
                MenuItem { text: win.words.menuSupport; onTriggered: supportDialog.open() }
                MenuItem { text: win.words.menuFeedback; onTriggered: win.openFeedback() }
                MenuItem { text: win.words.menuEgress || ""; onTriggered: { backend.egressOpen(); egressDialog.open() } }
                MenuSeparator {}
                MenuItem { text: "About HypoDJ"; onTriggered: aboutDialog.open() }
            }
        }
        ColumnLayout {
            anchors.fill: parent
            spacing: 0
            TabBar {
                id: tabs
                visible: !win.narrow
                Layout.alignment: Qt.AlignHCenter
                Layout.preferredWidth: Math.min(480, win.width - 24)
                Repeater { model: win.tabNames; TabButton { text: modelData } }
            }
            Label {
                visible: win.narrow
                text: win.tabNames[tabs.currentIndex]
                font.bold: true
                Layout.alignment: Qt.AlignHCenter
                Layout.margins: 8
            }
        }
    }

    footer: ColumnLayout {
        spacing: 0
        // What HypoDJ is about to do, newest first: the sentence and its countdown,
        // Cancel and Go now while it counts down, then the line it settled with.
        Frame {
            id: announceCard
            visible: win.announcev.length > 0
            Layout.fillWidth: true
            Layout.margins: 12
            Layout.bottomMargin: 0
            Accessible.name: "Announced"
            ColumnLayout {
                anchors.fill: parent
                Repeater {
                    model: win.announcev
                    delegate: RowLayout {
                        required property var modelData
                        Layout.fillWidth: true
                        ColumnLayout {
                            Layout.fillWidth: true
                            Label {
                                text: modelData.line
                                font.bold: modelData.live
                                opacity: modelData.live ? 1.0 : 0.7
                                wrapMode: Text.Wrap
                                textFormat: Text.PlainText
                                Layout.fillWidth: true
                            }
                            Label {
                                visible: modelData.detail !== ""
                                text: modelData.detail
                                opacity: 0.7
                                wrapMode: Text.Wrap
                                textFormat: Text.PlainText
                                Layout.fillWidth: true
                            }
                        }
                        Button {
                            visible: modelData.live
                            text: "Cancel"
                            Accessible.name: "Cancel: " + modelData.line
                            onClicked: backend.announceCancel(modelData.id)
                        }
                        Button {
                            visible: modelData.live
                            text: "Go now"
                            flat: true
                            Accessible.name: "Go now: " + modelData.line
                            onClicked: backend.announceGo(modelData.id)
                        }
                    }
                }
            }
        }
        // HypoDJ's last reply. Answers run to several lines, so a card, not a toast.
        Frame {
            id: replyCard
            visible: false
            Layout.fillWidth: true
            Layout.margins: 12
            Layout.bottomMargin: 0
            RowLayout {
                anchors.fill: parent
                Label {
                    text: backend.reply
                    wrapMode: Text.Wrap
                    textFormat: Text.PlainText
                    Layout.fillWidth: true
                }
                ToolButton {
                    text: "✕"
                    Accessible.name: "Dismiss"
                    ToolTip.visible: hovered
                    ToolTip.text: "Dismiss"
                    Layout.alignment: Qt.AlignTop
                    onClicked: replyCard.visible = false
                }
            }
        }
        RowLayout {
            Layout.fillWidth: true
            Layout.margins: 12
            Layout.topMargin: 6
            Layout.bottomMargin: 6
            spacing: 6
            TextField {
                id: askField
                placeholderText: "Ask or tell HypoDJ - \"what is this\", \"play something calmer\""
                Accessible.name: "Ask or tell HypoDJ"
                Layout.fillWidth: true
                onAccepted: { backend.ask(text); text = "" }
            }
            // The status in words; the popup carries what the label had to drop.
            ToolButton {
                id: statusButton
                text: win.narrow ? (win.nowv.status.problem ? "Offline" : "Status") : win.nowv.status.label
                Accessible.name: "Server and offline status: " + win.nowv.status.label
                Layout.maximumWidth: 320
                contentItem: Label {
                    text: statusButton.text
                    elide: Text.ElideRight
                    verticalAlignment: Text.AlignVCenter
                }
                onClicked: statusPopup.open()
                Popup {
                    id: statusPopup
                    y: -height - 6
                    x: parent.width - width
                    width: 360
                    Label {
                        width: parent.width
                        text: win.nowv.status.details
                        wrapMode: Text.Wrap
                        textFormat: Text.PlainText
                    }
                }
            }
        }
        TabBar {
            visible: win.narrow
            Layout.fillWidth: true
            currentIndex: tabs.currentIndex
            onCurrentIndexChanged: tabs.currentIndex = currentIndex
            Repeater { model: win.tabNames; TabButton { text: modelData } }
        }
    }

    // Type to search (the GNOME pattern, done by hand: Qt Quick has no key-capture
    // widget). A printable key nobody else took - a focused text field takes its own
    // - brings the Search page forward with the key already in the field,
    // remembering the page and the focused item for Escape.
    property int searchReturnTab: -1
    property Item searchReturnFocus: null
    function startSearch(text) {
        if (tabs.currentIndex !== win.searchTab) {
            searchReturnTab = tabs.currentIndex
            searchReturnFocus = win.activeFocusItem
            tabs.currentIndex = win.searchTab
        }
        searchField.forceActiveFocus()
        if (text !== "") searchField.insert(searchField.length, text)
    }
    function stopSearch() {
        searchField.text = ""
        if (searchReturnTab >= 0) {
            tabs.currentIndex = searchReturnTab
            if (searchReturnFocus) searchReturnFocus.forceActiveFocus(); else body.forceActiveFocus()
        } else {
            body.forceActiveFocus()
        }
        searchReturnTab = -1
        searchReturnFocus = null
    }
    // Keyboard proof (DJQ_FOCUS_LOG): every focus move, by accessible name.
    onActiveFocusItemChanged: if (backend.env("DJQ_FOCUS_LOG") !== "" && activeFocusItem)
        console.log("djq-focus:", activeFocusItem.Accessible.name || activeFocusItem.toString(), "enabled=" + activeFocusItem.enabled)
    Shortcut { sequences: [StandardKey.Find]; onActivated: win.startSearch("") }

    ColumnLayout {
        id: body
        anchors.fill: parent
        spacing: 0
        focus: true
        Keys.onPressed: (event) => {
            const t = event.text
            if (t.length === 1 && t.charCodeAt(0) > 32 && t.charCodeAt(0) !== 127
                    && !(event.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.MetaModifier))) {
                win.startSearch(t)
                event.accepted = true
            }
        }
        // The server banner: a problem, said in words, with what still works.
        Pane {
            visible: win.nowv.banner !== ""
            Layout.fillWidth: true
            Label {
                anchors.fill: parent
                text: win.nowv.banner
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                font.bold: true
            }
        }

        // The one mention. Inline, not a popup: it waits for the person and never
        // times out on them. Closing it or either action is final (it is retired
        // the moment it shows).
        Pane {
            id: mentionBar
            visible: backend.mention
            Layout.fillWidth: true
            RowLayout {
                anchors.fill: parent
                Label { text: win.words.mentionTitle || ""; font.bold: true; Layout.fillWidth: true }
                Button { text: win.words.mentionTell || ""; flat: true; onClicked: { backend.hideMention(); win.openFeedback() } }
                Button { text: win.words.mentionSupport || ""; highlighted: true; onClicked: { backend.hideMention(); supportDialog.open() } }
                ToolButton {
                    text: "✕"
                    Accessible.name: win.words.close || "Close"
                    ToolTip.visible: hovered
                    ToolTip.text: win.words.close || "Close"
                    onClicked: backend.hideMention()
                }
            }
        }

        StackLayout {
            currentIndex: tabs.currentIndex
            Layout.fillWidth: true
            Layout.fillHeight: true

            // Playing: the instrument, then Up Next.
            ScrollView {
                id: playingScroll
                contentWidth: availableWidth
                ColumnLayout {
                    width: Math.min(760, playingScroll.availableWidth - 24)
                    x: (playingScroll.availableWidth - width) / 2
                    spacing: 18

                    Item { Layout.preferredHeight: 0 }
                    Rectangle {
                        id: instrument
                        objectName: "instrument"
                        Layout.fillWidth: true
                        Layout.preferredHeight: instGrid.implicitHeight + 48
                        radius: 12
                        // High contrast (inst null): the plain room.
                        color: win.inst ? win.inst.ground : palette.window
                        readonly property color ink: win.inst ? win.inst.ink : palette.windowText
                        readonly property color quiet: win.inst ? win.inst.quiet : palette.windowText
                        readonly property color ember: win.inst ? win.inst.ember : palette.windowText

                        GridLayout {
                            id: instGrid
                            anchors.fill: parent
                            anchors.margins: 24
                            columns: win.narrow ? 1 : 2
                            columnSpacing: 24
                            rowSpacing: 18

                            Rectangle {
                                Layout.preferredWidth: 220
                                Layout.preferredHeight: 220
                                Layout.alignment: Qt.AlignHCenter | Qt.AlignTop
                                radius: 8
                                color: Qt.rgba(instrument.ink.r, instrument.ink.g, instrument.ink.b, 0.08)
                                clip: true
                                Image {
                                    anchors.fill: parent
                                    source: backend.cover
                                    fillMode: Image.PreserveAspectCrop
                                    asynchronous: true
                                    Accessible.name: "Cover"
                                }
                            }
                            ColumnLayout {
                                Layout.fillWidth: true
                                Layout.alignment: Qt.AlignVCenter
                                spacing: 6
                                Label {
                                    text: win.nowv.title
                                    color: instrument.ink
                                    font.pointSize: Qt.application.font.pointSize * 1.8
                                    font.bold: true
                                    wrapMode: Text.Wrap
                                    Layout.fillWidth: true
                                }
                                Label {
                                    visible: text !== ""
                                    text: win.nowv.artist
                                    color: instrument.ink
                                    font.pointSize: Qt.application.font.pointSize * 1.2
                                    wrapMode: Text.Wrap
                                    Layout.fillWidth: true
                                }
                                Label {
                                    visible: text !== ""
                                    text: win.nowv.album
                                    color: instrument.quiet
                                    wrapMode: Text.Wrap
                                    Layout.fillWidth: true
                                }
                                // Ember: only what HypoDJ is holding for you.
                                Label {
                                    visible: text !== ""
                                    text: win.nowv.held
                                    color: instrument.ember
                                    font.bold: !win.inst
                                    font.pointSize: Math.max(1, Qt.application.font.pointSize - 1)
                                    Layout.fillWidth: true
                                }
                                RowLayout {
                                    spacing: 12
                                    Layout.topMargin: 6
                                    RoundButton {
                                        text: "⏮"
                                        font.pointSize: Qt.application.font.pointSize * 1.6
                                        flat: true
                                        palette.buttonText: instrument.ink
                                        Accessible.name: "Previous"
                                        ToolTip.visible: hovered
                                        ToolTip.text: "Previous"
                                        onClicked: backend.command("previous")
                                    }
                                    Button {
                                        text: win.nowv.playing ? "Pause" : "Play"
                                        Accessible.name: text
                                        onClicked: backend.command(win.nowv.verb)
                                    }
                                    RoundButton {
                                        text: "⏭"
                                        font.pointSize: Qt.application.font.pointSize * 1.6
                                        flat: true
                                        palette.buttonText: instrument.ink
                                        Accessible.name: "Next"
                                        ToolTip.visible: hovered
                                        ToolTip.text: "Next"
                                        onClicked: backend.command("next")
                                    }
                                }
                                RowLayout {
                                    Layout.fillWidth: true
                                    Label { text: "Volume"; color: instrument.quiet }
                                    Slider {
                                        id: volume
                                        from: 0; to: 100; stepSize: 1
                                        enabled: win.nowv.volume >= 0
                                        value: Math.max(0, win.nowv.volume)
                                        Accessible.name: "Volume"
                                        Layout.fillWidth: true
                                        // Only the user's own move sends; a refresh never echoes.
                                        onMoved: backend.command("setvol " + Math.round(value))
                                    }
                                }
                            }
                        }
                    }

                    Label { text: "Up Next"; font.bold: true }
                    Rows {
                        rows: win.nowv.upNext
                        empty: "Nothing queued"
                        emptySub: "The queue ends after this track."
                        down: win.nowv.down
                        onActivated: (r) => backend.command("play " + r.pos)
                    }
                    Item { Layout.preferredHeight: 12 }
                }
            }

            // Albums: the list, then an album's tracks.
            StackView {
                id: albumsStack
                clip: true
                initialItem: ScrollView {
                    id: albumsScroll
                    contentWidth: availableWidth
                    ColumnLayout {
                        width: Math.min(760, albumsScroll.availableWidth - 24)
                        x: (albumsScroll.availableWidth - width) / 2
                        spacing: 12
                        Item { Layout.preferredHeight: 0 }
                        Label {
                            visible: text !== ""
                            text: win.albumsv.note
                            opacity: 0.7
                            wrapMode: Text.Wrap
                            Layout.fillWidth: true
                        }
                        Rows {
                            id: albumsList
                            objectName: "albumsList"
                            rows: win.albumsv.rows
                            chevron: true
                            down: win.nowv.down
                            onActivated: (r) => win.openAlbumIn(albumsStack, r.uri, r.title)
                        }
                        Item { Layout.preferredHeight: 12 }
                    }
                }
            }

            // Artists: the index, then an artist's albums, then an album's tracks.
            StackView {
                id: artistsStack
                clip: true
                initialItem: ScrollView {
                    id: artistsScroll
                    contentWidth: availableWidth
                    ColumnLayout {
                        width: Math.min(760, artistsScroll.availableWidth - 24)
                        x: (artistsScroll.availableWidth - width) / 2
                        spacing: 12
                        Item { Layout.preferredHeight: 0 }
                        Label {
                            visible: text !== ""
                            text: win.artistsv.note
                            opacity: 0.7
                            wrapMode: Text.Wrap
                            Layout.fillWidth: true
                        }
                        Rows {
                            id: artistsList
                            objectName: "artistsList"
                            rows: win.artistsv.rows
                            chevron: true
                            onActivated: (r) => backend.openArtist(r.uri, r.title)
                        }
                        Item { Layout.preferredHeight: 12 }
                    }
                }
            }

            // Search.
            ScrollView {
                id: searchScroll
                contentWidth: availableWidth
                ColumnLayout {
                    width: Math.min(760, searchScroll.availableWidth - 24)
                    x: (searchScroll.availableWidth - width) / 2
                    spacing: 12
                    Item { Layout.preferredHeight: 0 }
                    TextField {
                        id: searchField
                        placeholderText: "Artists, albums, songs"
                        Accessible.name: "Search the library"
                        Keys.onEscapePressed: win.stopSearch()
                        Layout.fillWidth: true
                        onTextChanged: searchDelay.restart()
                        Timer { id: searchDelay; interval: 250; onTriggered: backend.searchFor(searchField.text) }
                    }
                    ColumnLayout {
                        visible: !win.searchv || win.searchv.error !== "" || win.searchv.hits.length === 0
                        Layout.fillWidth: true
                        Layout.topMargin: 60
                        spacing: 8
                        Label {
                            text: !win.searchv ? "Search the library" : win.searchv.error !== "" ? "Search did not work" : "No results"
                            font.pointSize: Qt.application.font.pointSize * 1.5
                            font.bold: true
                            Layout.alignment: Qt.AlignHCenter
                        }
                        Label {
                            text: !win.searchv ? "Type to find artists, albums and songs." : win.searchv.error !== "" ? win.searchv.error : "Nothing matches \"" + win.searchv.query + "\"."
                            opacity: 0.7
                            wrapMode: Text.Wrap
                            horizontalAlignment: Text.AlignHCenter
                            Layout.fillWidth: true
                        }
                    }
                    Rows {
                        visible: !!win.searchv && win.searchv.hits.length > 0
                        down: win.nowv.down
                        rows: win.searchv ? win.searchv.hits.map(h => ({ "title": h.title, "sub": h.sub, "uri": h.uri, "glyph": h.kind === "artist" ? "☺" : h.kind === "album" ? "◎" : "♪" })) : []
                        onActivated: (r) => backend.playUri(r.uri)
                    }
                    Item { Layout.preferredHeight: 12 }
                }
            }
        }
    }

    Component {
        id: artistPage
        ScrollView {
            id: artistScroll
            objectName: "artistPage"
            property var v: win.artistv
            contentWidth: availableWidth
            ColumnLayout {
                width: Math.min(760, artistScroll.availableWidth - 24)
                x: (artistScroll.availableWidth - width) / 2
                spacing: 18
                Item { Layout.preferredHeight: 0 }
                RowLayout {
                    Layout.fillWidth: true
                    ToolButton {
                        text: "‹"
                        Accessible.name: "Back to Artists"
                        ToolTip.visible: hovered
                        ToolTip.text: "Back to Artists"
                        onClicked: artistsStack.pop()
                    }
                    Label {
                        text: artistScroll.v.name
                        font.pointSize: Qt.application.font.pointSize * 1.5
                        font.bold: true
                        elide: Text.ElideRight
                        Layout.fillWidth: true
                    }
                }
                Label {
                    visible: artistScroll.v.rows.length === 0
                    text: "No albums by this artist."
                    opacity: 0.7
                }
                Rows {
                    rows: artistScroll.v.rows
                    chevron: true
                    down: win.nowv.down
                    onActivated: (r) => win.openAlbumIn(artistsStack, r.uri, r.title)
                }
                Item { Layout.preferredHeight: 12 }
            }
        }
    }

    Component {
        id: albumPage
        ScrollView {
            id: albumScroll
            objectName: "albumPage"
            property var v: win.albumv
            contentWidth: availableWidth
            ColumnLayout {
                width: Math.min(760, albumScroll.availableWidth - 24)
                x: (albumScroll.availableWidth - width) / 2
                spacing: 18
                Item { Layout.preferredHeight: 0 }
                RowLayout {
                    Layout.fillWidth: true
                    ToolButton {
                        text: "‹"
                        Accessible.name: "Back"
                        ToolTip.visible: hovered
                        ToolTip.text: "Back"
                        onClicked: albumScroll.StackView.view.pop()
                    }
                    Label {
                        text: albumScroll.v.title
                        font.pointSize: Qt.application.font.pointSize * 1.5
                        font.bold: true
                        elide: Text.ElideRight
                        Layout.fillWidth: true
                    }
                    Button {
                        text: "Play Album"
                        highlighted: true
                        onClicked: backend.playUri(albumScroll.v.uri)
                    }
                }
                Rows {
                    rows: albumScroll.v.rows
                    down: win.nowv.down
                    onActivated: (r) => backend.playUri(r.uri)
                }
                Item { Layout.preferredHeight: 12 }
            }
        }
    }

    // First-run setup: three fields and a store choice over hypodj-setup, the same
    // core as djc setup, dj-gui and djg. Test echoes the plan; Write applies it.
    Dialog {
        id: setupDialog
        title: "Connect your music server"
        modal: true
        closePolicy: Popup.NoAutoClose
        anchors.centerIn: parent
        width: Math.min(640, win.width - 24)
        // The echo answers for the fields as they were when Test ran.
        property bool fresh: false
        readonly property bool done: !!(win.setupv && win.setupv.done)
        ColumnLayout {
            width: parent.width
            spacing: 6
            Label {
                Layout.fillWidth: true
                wrapMode: Text.Wrap
                text: "No hypodj daemon is answering and there is no config yet. Give your OpenSubsonic server (Navidrome, Gonic, ...); nothing is written until you choose Write."
            }
            Label { text: "Server address" }
            TextField { id: setupUrl; Layout.fillWidth: true; placeholderText: "https://music.example.com"; enabled: !setupDialog.done; onTextChanged: setupDialog.fresh = false }
            Label { text: "Username" }
            TextField { id: setupUser; Layout.fillWidth: true; enabled: !setupDialog.done; onTextChanged: setupDialog.fresh = false }
            Label { text: "Password" }
            TextField { id: setupPass; Layout.fillWidth: true; echoMode: TextInput.Password; enabled: !setupDialog.done; onTextChanged: setupDialog.fresh = false }
            Label { text: "Keep the password in" }
            ComboBox {
                id: setupStore
                Layout.fillWidth: true
                enabled: !setupDialog.done
                model: ["The OS keyring, else a private file", "The OS keyring only", "A private file next to the config"]
                onCurrentIndexChanged: setupDialog.fresh = false
            }
            Label { Layout.fillWidth: true; wrapMode: Text.Wrap; opacity: 0.7; text: "Config: " + (win.setupv ? win.setupv.config : "") }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                font.bold: !!(win.setupv && win.setupv.state === "refused")
                visible: text !== ""
                text: win.setupv ? win.setupv.lines.join("\n") : ""
            }
        }
        footer: DialogButtonBox {
            Button {
                id: setupTestButton
                text: "Test"
                enabled: !(win.setupv && (win.setupv.busy || win.setupv.done))
                DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
                onClicked: { setupDialog.fresh = true; backend.setupTest(setupUrl.text, setupUser.text, setupPass.text, setupStore.currentIndex) }
            }
            Button {
                id: setupWriteButton
                text: "Write"
                highlighted: true
                enabled: setupDialog.fresh && !!(win.setupv && win.setupv.armable && !win.setupv.done)
                DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
                onClicked: backend.setupWrite()
            }
        }
    }

    // Setup's headless proof hook: with DJQ_SCREENSHOT, fill from DJQ_SETUP_URL /
    // DJQ_SETUP_USER / DJQ_SETUP_PASSWORD, press Test, press Write when
    // DJQ_SETUP_WRITE=1, grab the window after DJQ_SETTLE seconds and quit.
    QtObject {
        id: setupProof
        function begin() {
            if (proof.path === "" || backend.env("DJQ_SETUP_URL") === "") return
            setupUrl.text = backend.env("DJQ_SETUP_URL")
            setupUser.text = backend.env("DJQ_SETUP_USER")
            setupPass.text = backend.env("DJQ_SETUP_PASSWORD")
            setupPress.start()
            if (backend.env("DJQ_SETUP_WRITE") === "1") setupWriteLater.start()
            setupShoot.start()
        }
    }
    Timer { id: setupPress; interval: 1000; onTriggered: setupTestButton.clicked() }
    Timer { id: setupWriteLater; interval: proof.settle * 500; onTriggered: if (setupWriteButton.enabled) setupWriteButton.clicked() }
    Timer {
        id: setupShoot
        interval: proof.settle * 1000
        onTriggered: {
            if (!backend.screenshot(proof.path)) console.error("djq: screenshot failed")
            Qt.quit()
        }
    }

    // What leaves this machine: the core's headline, one row per path with a switch
    // for each third-party one, and the echo with the core's two choices before
    // anything is turned on (docs/design/egress.md).
    Dialog {
        id: egressDialog
        title: win.egressv ? win.egressv.title : ""
        modal: true
        anchors.centerIn: parent
        width: Math.min(620, win.width - 24)
        readonly property var pending: win.egressv ? win.egressv.pending : null
        ColumnLayout {
            width: parent.width
            spacing: 10
            Label {
                visible: !!(win.egressv && win.egressv.said.length)
                text: win.egressv ? win.egressv.said.join("\n") : ""
                font.bold: true
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
            Label {
                text: win.egressv ? win.egressv.head.join("\n") : ""
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
            Repeater {
                model: win.egressv ? win.egressv.rows : []
                RowLayout {
                    required property var modelData
                    Layout.fillWidth: true
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 2
                        Label {
                            text: modelData.line
                            font.family: "monospace"
                            elide: Text.ElideRight
                            textFormat: Text.PlainText
                            Layout.fillWidth: true
                        }
                        // Whose terms the path runs under, shown whether it is on or off.
                        Label {
                            visible: !!modelData.terms
                            text: modelData.terms || ""
                            opacity: 0.8
                            wrapMode: Text.Wrap
                            textFormat: Text.PlainText
                            Layout.fillWidth: true
                        }
                    }
                    Switch {
                        visible: modelData.switchable
                        checked: modelData.on
                        enabled: !egressDialog.pending
                        Accessible.name: modelData.name
                        onToggled: backend.egressToggle(modelData.id, checked)
                    }
                }
            }
            // The echo: what would leave, to whom, when. Nothing is written until
            // the first choice is pressed.
            Label {
                visible: !!egressDialog.pending
                text: egressDialog.pending ? egressDialog.pending.lines.join("\n") : ""
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
            RowLayout {
                visible: !!egressDialog.pending
                Layout.alignment: Qt.AlignRight
                Button { text: win.egressv ? win.egressv.choiceOff : ""; onClicked: backend.egressCancel() }
                Button { text: win.egressv ? win.egressv.choiceOn : ""; highlighted: true; onClicked: backend.egressConfirm() }
            }
            Label {
                text: win.egressv && win.egressv.lines.length ? win.egressv.lines[win.egressv.lines.length - 1] : ""
                opacity: 0.7
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
        }
        footer: DialogButtonBox {
            standardButtons: DialogButtonBox.Close
        }
        onClosed: backend.egressCancel()
    }

    // Support HypoDJ: the page in pieces, the two links, feedback, and the
    // honour-system button (or, for a supporter, thanks and its undo).
    Dialog {
        id: supportDialog
        title: win.words.menuSupport || ""
        modal: true
        anchors.centerIn: parent
        width: Math.min(460, win.width - 24)
        ColumnLayout {
            width: parent.width
            spacing: 12
            Label {
                text: backend.supporter ? win.words.supporterIntro : win.words.intro
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                Layout.fillWidth: true
            }
            Repeater {
                model: backend.supporter ? [] : [[win.words.payOnce, win.words.payOnceUrl], [win.words.monthly, win.words.monthlyUrl]]
                ItemDelegate {
                    required property var modelData
                    text: modelData[0] + "  \u2197"
                    Accessible.name: modelData[0]
                    ToolTip.visible: hovered
                    ToolTip.text: modelData[1]
                    Layout.fillWidth: true
                    onClicked: backend.openUrl(modelData[1])
                }
            }
            Label {
                visible: backend.supporter
                text: (win.words.portal || "") + ": " + (win.words.portalWhere || "")
                wrapMode: Text.Wrap
                Layout.fillWidth: true
            }
            ItemDelegate {
                text: (win.words.menuFeedback || "") + "  \u203a"
                Layout.fillWidth: true
                onClicked: { supportDialog.close(); win.openFeedback() }
            }
            Label {
                visible: !backend.supporter
                text: win.words.vendor || ""
                opacity: 0.7
                font.pointSize: Math.max(1, Qt.application.font.pointSize - 1)
                wrapMode: Text.Wrap
                Layout.fillWidth: true
            }
            Button {
                text: backend.supporter ? win.words.forget : win.words.iSupport
                Layout.alignment: Qt.AlignHCenter
                onClicked: {
                    if (backend.supporter) backend.forgetSupporter(); else backend.markSupporter()
                    supportDialog.close()
                }
            }
        }
        footer: DialogButtonBox {
            Button { text: win.words.close || "Close"; DialogButtonBox.buttonRole: DialogButtonBox.RejectRole }
        }
    }

    // Send Feedback: the included context (read-only, expandable), the person's
    // words, the journal opt-in showing exactly what it would attach, and the two
    // hand-offs, each behind a confirm. Nothing is sent from here.
    Dialog {
        id: feedbackDialog
        property string context: ""
        property string journal: ""
        title: win.words.menuFeedback || ""
        modal: true
        anchors.centerIn: parent
        width: Math.min(560, win.width - 24)
        function begin(ctx, jr) {
            context = ctx
            journal = jr
            draft.text = ""
            attach.checked = false
            showContext.checked = false
            open()
        }
        ColumnLayout {
            width: parent.width
            spacing: 10
            Label { text: win.words.draftNote || ""; opacity: 0.7; wrapMode: Text.Wrap; Layout.fillWidth: true }
            Switch { id: showContext; text: win.words.included || "" }
            Label {
                visible: showContext.checked
                text: feedbackDialog.context
                textFormat: Text.PlainText
                wrapMode: Text.Wrap
                Layout.fillWidth: true
                Layout.leftMargin: 12
            }
            Label { text: win.words.prompt || ""; font.bold: true }
            ScrollView {
                Layout.fillWidth: true
                Layout.preferredHeight: 150
                TextArea {
                    id: draft
                    wrapMode: TextEdit.Wrap
                    Accessible.name: win.words.prompt || ""
                }
            }
            CheckBox { id: attach; text: win.words.journalBox || "" }
            Label {
                visible: attach.checked
                text: feedbackDialog.journal === "" ? win.words.journalNone : feedbackDialog.journal.split("\n").map(l => "- " + l).join("\n")
                textFormat: Text.PlainText
                opacity: 0.7
                wrapMode: Text.Wrap
                Layout.fillWidth: true
            }
            RowLayout {
                Layout.alignment: Qt.AlignHCenter
                spacing: 12
                Button {
                    text: win.words.sendMail || ""
                    highlighted: true
                    enabled: draft.text.trim() !== ""
                    onClicked: handoff.ask(true)
                }
                Button {
                    text: win.words.sendIssue || ""
                    enabled: draft.text.trim() !== ""
                    onClicked: handoff.ask(false)
                }
            }
        }
        footer: DialogButtonBox {
            Button { text: win.words.cancel || "Cancel"; DialogButtonBox.buttonRole: DialogButtonBox.RejectRole }
        }
    }

    // The clipboard, written only on the person's "Copy Full Text".
    TextEdit { id: clip; visible: false }

    // The explicit confirm before the draft leaves the app for the person's own
    // mail app or browser.
    Dialog {
        id: handoff
        property string url: ""
        property string cutText: ""
        property bool failed: false
        modal: true
        anchors.centerIn: parent
        width: Math.min(440, win.width - 24)
        function ask(mail) {
            url = backend.feedbackUrl(mail, draft.text, attach.checked)
            if (url === "") return
            cutText = backend.feedbackCutText(mail, draft.text, attach.checked)
            failed = false
            title = mail ? win.words.confirmMail : win.words.confirmIssue
            open()
        }
        ColumnLayout {
            width: parent.width
            Label {
                Layout.fillWidth: true
                text: handoff.failed ? handoff.url
                    : (win.words.confirmBody || "") + (handoff.cutText !== "" ? "\n\n" + (win.words.cutNote || "") : "")
                textFormat: Text.PlainText
                wrapMode: handoff.failed ? Text.WrapAnywhere : Text.WordWrap
            }
        }
        footer: DialogButtonBox {
            Button { text: handoff.failed ? (win.words.close || "Close") : (win.words.cancel || "Cancel"); DialogButtonBox.buttonRole: DialogButtonBox.RejectRole }
            Button {
                visible: !handoff.failed && handoff.cutText !== ""
                text: win.words.copyFull || "Copy Full Text"
                DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
                onClicked: {
                    clip.text = handoff.cutText
                    clip.selectAll()
                    clip.copy()
                    clip.text = ""
                    backend.reply = win.words.copied
                    replyCard.visible = true
                }
            }
            Button {
                visible: !handoff.failed
                text: win.words.open || "Open"
                highlighted: true
                DialogButtonBox.buttonRole: DialogButtonBox.ApplyRole
                onClicked: {
                    if (backend.openUrl(handoff.url)) {
                        handoff.close()
                        feedbackDialog.close()
                        backend.reply = win.words.handed
                        replyCard.visible = true
                    } else {
                        handoff.failed = true
                        handoff.title = win.words.noHandler
                    }
                }
            }
        }
    }

    Dialog {
        id: aboutDialog
        title: "About HypoDJ"
        modal: true
        anchors.centerIn: parent
        width: Math.min(420, win.width - 24)
        ColumnLayout {
            width: parent.width
            spacing: 8
            Label { text: "HypoDJ " + (win.words.version || ""); font.bold: true }
            Label {
                text: "A listening companion: your Subsonic library, played by a daemon you can talk to."
                wrapMode: Text.Wrap
                Layout.fillWidth: true
            }
            Label { text: "Guilherme Fontes \u00b7 FSL-1.1-MIT"; opacity: 0.7 }
            Repeater {
                model: [["Website", "https://github.com/FamiliarTools/hypodj"], ["Report an Issue", "https://github.com/FamiliarTools/hypodj/issues"], [win.words.payOnce, win.words.payOnceUrl], [win.words.monthly, win.words.monthlyUrl]]
                ItemDelegate {
                    required property var modelData
                    text: modelData[0] + "  \u2197"
                    Layout.fillWidth: true
                    onClicked: backend.openUrl(modelData[1])
                }
            }
        }
        footer: DialogButtonBox {
            Button { text: win.words.close || "Close"; DialogButtonBox.buttonRole: DialogButtonBox.RejectRole }
        }
    }

    // Headless proof hook: with DJQ_SCREENSHOT=<png> show DJQ_PAGE (playing, albums,
    // album, artists, artist, artist-album, search), optionally run DJQ_SEARCH or DJQ_ASK, grab the whole window
    // after DJQ_SETTLE seconds and quit. It reads the window's own frame, never the
    // screen.
    QtObject {
        id: proof
        readonly property string path: backend.env("DJQ_SCREENSHOT")
        readonly property string page: backend.env("DJQ_PAGE") || "playing"
        readonly property int settle: Number(backend.env("DJQ_SETTLE")) || 6
        function begin() {
            if (path === "") return
            tabs.currentIndex = ({ "playing": 0, "albums": 1, "album": 1, "artists": 2, "artist": 2, "artist-album": 2, "search": 3 })[page] || 0
            const s = backend.env("DJQ_SEARCH")
            if (s !== "") searchField.text = s
            const a = backend.env("DJQ_ASK")
            if (a !== "") backend.ask(a)
            // DJQ_ANSWER=cancel|go: answer the newest live announcement the way its
            // Cancel or Go now button does, DJQ_ANSWER_AT seconds in (default 2).
            if (backend.env("DJQ_ANSWER") !== "") answerLater.start()
            // DJQ_OPEN: support | feedback | about | egress (DJQ_FEEDBACK_BODY prefills,
            // DJQ_FEEDBACK_JOURNAL ticks the box, DJQ_FEEDBACK_SEND presses a send).
            const o = backend.env("DJQ_OPEN")
            if (o === "support") supportDialog.open()
            else if (o === "about") aboutDialog.open()
            else if (o === "egress") { backend.egressOpen(); egressDialog.open() }
            else if (o === "feedback") win.openFeedback()
            if (o === "feedback") fillDraft.start()
            if (page === "album") openFirst.start()
            if (page === "artist" || page === "artist-album") openFirstArtist.start()
            shoot.start()
        }
    }
    Timer {
        id: answerLater
        interval: (Number(backend.env("DJQ_ANSWER_AT")) || 2) * 1000
        onTriggered: {
            const answer = backend.env("DJQ_ANSWER")
            if (answer !== "go" && answer !== "cancel") { console.error("djq: DJQ_ANSWER: \"" + answer + "\" is not cancel or go"); return }
            const live = win.announcev.filter(r => r.newest)
            if (live.length === 0) { console.error("djq: DJQ_ANSWER: nothing announced to answer"); return }
            if (answer === "go") backend.announceGo(live[0].id)
            else backend.announceCancel(live[0].id)
        }
    }
    Timer {
        id: fillDraft
        interval: 1500
        onTriggered: {
            draft.text = backend.env("DJQ_FEEDBACK_BODY")
            if (backend.env("DJQ_FEEDBACK_JOURNAL") !== "") attach.checked = true
            showContext.checked = true
            // DJQ_FEEDBACK_SEND=mail|issue presses that button (the confirm opens;
            // nothing is handed over until Open).
            var send = backend.env("DJQ_FEEDBACK_SEND")
            if (send !== "") handoff.ask(send === "mail")
        }
    }
    Timer {
        id: openFirst
        interval: Math.max(2, proof.settle - 4) * 1000
        onTriggered: if (win.albumsv.rows.length > 0) win.openAlbumIn(albumsStack, win.albumsv.rows[0].uri, win.albumsv.rows[0].title)
    }
    Timer {
        id: openFirstArtist
        interval: Math.max(2, proof.settle - 4) * 1000
        onTriggered: if (win.artistsv.rows.length > 0) backend.openArtist(win.artistsv.rows[0].uri, win.artistsv.rows[0].title)
    }
    // artist-album: once the artist's albums land, open the first of them.
    Connections {
        target: backend
        enabled: proof.page === "artist-album"
        function onArtistOpened() { if (win.artistv.rows.length > 0) win.openAlbumIn(artistsStack, win.artistv.rows[0].uri, win.artistv.rows[0].title) }
    }
    Timer {
        id: shoot
        interval: proof.settle * 1000
        onTriggered: {
            // The proof reads this: how many announcement rows were on screen.
            console.error("djq-rows: " + win.announcev.length + " live: " + win.announcev.filter(r => r.live).length)
            if (!backend.screenshot(proof.path)) console.error("djq: screenshot failed")
            Qt.quit()
        }
    }
}
