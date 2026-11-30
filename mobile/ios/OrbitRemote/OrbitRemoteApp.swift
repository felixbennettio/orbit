import SwiftUI

@main
struct OrbitRemoteApp: App {
    var body: some Scene { WindowGroup { SessionList() } }
}

struct SessionList: View {
    @AppStorage("orbit.endpoint") private var endpoint = ""
    @State private var token = AccessKey.read()
    @State private var refreshingKey = UUID()
    @State private var sessions: [RemoteSession] = []
    @State private var error: String?
    @State private var editing = false
    @Environment(\.scenePhase) private var scene

    var body: some View {
        NavigationStack {
            List {
                if let error { Label(error, systemImage: "exclamationmark.circle") }
                ForEach(sessions) { session in
                    if let api = try? OrbitAPI(endpoint: endpoint, token: token) {
                        NavigationLink {
                            Transcript(session: session, api: api)
                        } label: {
                            Label(session.label, systemImage: session.active ? "terminal.fill" : "terminal")
                                .badge(session.active ? "Connected" : "Ended")
                        }
                    }
                }
            }
            .overlay {
                if sessions.isEmpty && error == nil {
                    if endpoint.isEmpty {
                        ContentUnavailableView {
                            Label("Connect to Orbit", systemImage: "desktopcomputer")
                        } actions: {
                            Button("Server settings") { editing = true }.orbitButton()
                        }
                    } else {
                        ContentUnavailableView("No sessions", systemImage: "terminal", description: Text("Open a managed session in Orbit."))
                    }
                }
            }
            .navigationTitle("Orbit Remote")
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button("Server settings", systemImage: "gearshape") { editing = true }
                }
            }
            .sheet(isPresented: $editing) {
                ServerSettings(endpoint: endpoint, token: token) { address, key in
                    endpoint = address
                    token = key
                    sessions = []
                    refreshingKey = UUID()
                }
            }
            .task(id: RefreshIdentity(key: refreshingKey, foreground: scene == .active)) {
                guard scene == .active else { return }
                while !Task.isCancelled {
                    await reload()
                    try? await Task.sleep(for: .seconds(4))
                }
            }
            .refreshable { await reload() }
        }
    }

    private struct RefreshIdentity: Equatable {
        let key: UUID
        let foreground: Bool
    }

    private func reload() async {
        guard !endpoint.isEmpty else { return }
        do {
            let current = try await OrbitAPI(endpoint: endpoint, token: token).sessions()
            try Task.checkCancellation()
            sessions = current
            error = nil
        } catch {
            if !Task.isCancelled { self.error = error.localizedDescription }
        }
    }
}

private struct ServerSettings: View {
    @State var endpoint: String
    @State var token: String
    let onSave: (String, String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                TextField("HTTPS server address", text: $endpoint)
                    .textInputAutocapitalization(.never)
                    .keyboardType(.URL)
                    .autocorrectionDisabled()
                SecureField("Access token", text: $token)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                if let error { Text(error).foregroundStyle(.red) }
            }
            .navigationTitle("Server settings")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) { Button("Save", action: save) }
            }
        }
    }

    private func save() {
        do {
            _ = try OrbitAPI(endpoint: endpoint, token: token)
            try AccessKey.save(token)
            onSave(endpoint, token)
            dismiss()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct Transcript: View {
    let session: RemoteSession
    let api: OrbitAPI
    @Environment(\.scenePhase) private var scene
    @State private var rows: [RemoteEvent] = []
    @State private var cursor: UInt64 = 0
    @State private var approval: RemoteApproval?
    @State private var confirming: RemoteApproval?
    @State private var active = true
    @State private var lostHistory = false
    @State private var error: String?
    @State private var sendError: String?
    @State private var draft = ""
    @State private var action = "prompt"
    @State private var sending = false

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if lostHistory { Text("Showing the most recent output.").foregroundStyle(.secondary) }
                ForEach(rows) { row in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(row.kind == "user" ? "You" : row.kind == "assistant" ? "Pi" : row.kind.capitalized)
                            .font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                        Text(row.text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(12)
                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 16))
                }
            }
            .padding()
        }
        .navigationTitle(session.label)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            Button("Stop turn", systemImage: "stop.circle") { send("stop") }
                .disabled(sending || !active)
        }
        .safeAreaInset(edge: .bottom) {
            VStack(alignment: .leading, spacing: 10) {
                if let message = sendError ?? error { Text(message).font(.footnote).foregroundStyle(.orange) }
                if let approval {
                    VStack(alignment: .leading, spacing: 8) {
                        Label("Permission requested", systemImage: "lock.shield").font(.headline)
                        ScrollView { Text(approval.title).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled) }
                            .frame(maxHeight: 120)
                        HStack {
                            if approval.deny { Button("Deny", role: .destructive) { send("deny", approvalID: approval.id) } }
                            if approval.allow { Button("Allow once") { confirming = approval }.orbitButton() }
                        }
                        .disabled(sending)
                    }
                    .padding(10)
                }
                if active {
                    HStack(alignment: .bottom) {
                        Picker("Delivery", selection: $action) {
                            Text("Send").tag("prompt")
                            Text("Queue").tag("queue")
                            Text("Steer").tag("steer")
                        }
                        .labelsHidden()
                        TextField("Message Orbit", text: $draft, axis: .vertical).lineLimit(1...4)
                            .padding(.vertical, 9)
                        Button("Send message", systemImage: "arrow.up") { send(action, text: draft) }
                            .labelStyle(.iconOnly)
                            .orbitButton()
                            .disabled(sending || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                } else {
                    Text("Session ended").foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(.regularMaterial)
        }
        .confirmationDialog("Allow this action once?", isPresented: Binding(
            get: { confirming != nil }, set: { if !$0 { confirming = nil } }
        ), titleVisibility: .visible, presenting: confirming) { request in
            Button("Allow once") { send("approve", approvalID: request.id) }
            Button("Cancel", role: .cancel) {}
        } message: { request in
            Text(request.title)
        }
        .task(id: scene == .active) {
            guard scene == .active else { return }
            await poll()
        }
    }

    private func poll() async {
        while !Task.isCancelled {
            do {
                let batch = try await api.events(id: session.id, after: cursor)
                try Task.checkCancellation()
                if batch.reset { rows = []; lostHistory = true }
                for event in batch.events {
                    if event.kind == "assistant", rows.last?.kind == "assistant" {
                        rows[rows.count - 1].text += event.text
                    } else {
                        rows.append(event)
                    }
                }
                if rows.count > 600 { rows.removeFirst(rows.count - 600); lostHistory = true }
                cursor = batch.cursor
                approval = batch.approval
                active = batch.active
                error = nil
                if !active { return }
                if cursor == 0 { try await Task.sleep(for: .seconds(1)) }
            } catch {
                if Task.isCancelled { return }
                self.error = error.localizedDescription
                if let remote = error as? RemoteError {
                    if case .rejected(404) = remote { active = false; approval = nil; return }
                }
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }

    private func send(_ action: String, text: String? = nil, approvalID: String? = nil) {
        guard !sending else { return }
        sending = true
        sendError = nil
        Task {
            defer { sending = false }
            do {
                try await api.send(id: session.id, action: action, text: text, approvalID: approvalID)
                if let text, draft == text { draft = "" }
            } catch {
                sendError = error.localizedDescription
            }
        }
    }
}

private extension View {
    @ViewBuilder func orbitButton() -> some View {
        if #available(iOS 26.0, *) {
            buttonStyle(.glass)
        } else {
            buttonStyle(.bordered)
        }
    }
}
