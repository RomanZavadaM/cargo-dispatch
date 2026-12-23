import CryptoKit
import Foundation

public struct PendingMediaMetadata: Codable, Equatable, Identifiable, Sendable {
    public let documentId: String
    public let originalName: String
    public let mimeType: String
    public let pointId: String?
    public let createdAtUnixMs: UInt64
    public let payloadFile: String
    /// HTTP status of a refusal that is not retried until the driver asks.
    public var rejectedStatus: Int?

    public var id: String { documentId }

    public init(
        documentId: String,
        originalName: String,
        mimeType: String,
        pointId: String?,
        createdAtUnixMs: UInt64,
        payloadFile: String,
        rejectedStatus: Int? = nil
    ) {
        self.documentId = documentId
        self.originalName = originalName
        self.mimeType = mimeType
        self.pointId = pointId
        self.createdAtUnixMs = createdAtUnixMs
        self.payloadFile = payloadFile
        self.rejectedStatus = rejectedStatus
    }
}

/// A stop marked as done that Control has not confirmed yet.
public struct PendingCompletion: Codable, Equatable, Sendable {
    public let pointId: String
    public let markedAtUnixMs: UInt64
}

private struct PendingOutboundState: Codable, Equatable, Sendable {
    // Written by 0.2.0 and earlier: only the newest position. Read once and moved to `track`.
    var location: LocationUpdate?
    var track: [LocationUpdate]?
    var media: [PendingMediaMetadata]
    var completions: [PendingCompletion]?
    /// Control refused a mark and the driver has not been told yet.
    var completionRefused: Bool?

    static let empty = PendingOutboundState(location: nil, track: [], media: [])
}

/// How often background tracking records a position; Android uses the same interval.
public enum TrackingInterval {
    public static let minimumMs: UInt64 = 15_000

    /// How long a position observed at `next` has to wait after the last recorded one.
    public static func waitMs(last: UInt64?, next: UInt64) -> UInt64 {
        guard let last, next >= last else { return 0 }
        let passed = next - last
        return passed >= minimumMs ? 0 : minimumMs - passed
    }
}

public actor PendingOutboundQueue {
    /// About two hours of tracking at one position every 15 seconds.
    public static let maxTrack = 500

    private let root: URL
    private let metadataURL: URL
    private let mediaDirectory: URL
    private let encoder: JSONEncoder
    private let decoder: JSONDecoder
    private var state: PendingOutboundState

    public init(root: URL) {
        self.root = root
        self.metadataURL = root.appending(path: "queue.json")
        self.mediaDirectory = root.appending(path: "media", directoryHint: .isDirectory)

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        self.encoder = encoder
        self.decoder = JSONDecoder()

        var restored = PendingOutboundState.empty
        if let data = try? Data(contentsOf: metadataURL),
           let saved = try? decoder.decode(PendingOutboundState.self, from: data) {
            restored = saved
        }
        if let legacy = restored.location {
            restored.location = nil
            restored.track = ((restored.track ?? []) + [legacy])
                .sorted { $0.observedAtUnixMs < $1.observedAtUnixMs }
        }
        self.state = restored
    }

    public static func forSession(
        baseRoot: URL,
        baseURL: URL,
        token: String
    ) -> PendingOutboundQueue {
        let normalized = baseURL.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let digest = SHA256.hash(data: Data("\(normalized)|\(token)".utf8))
        let key = digest.map { String(format: "%02x", $0) }.joined()
        return PendingOutboundQueue(root: baseRoot.appending(path: key, directoryHint: .isDirectory))
    }

    /// Keeps the positions recorded without a connection, oldest first.
    public func enqueueLocation(_ update: LocationUpdate) throws {
        var track = state.track ?? []
        if let newest = track.last, update.observedAtUnixMs <= newest.observedAtUnixMs {
            return
        }
        track.append(update)
        state.track = Array(track.suffix(Self.maxTrack))
        try persistState()
    }

    public func oldestLocation() -> LocationUpdate? {
        state.track?.first
    }

    public func removeLocation(through observedAtUnixMs: UInt64) throws {
        let track = state.track ?? []
        let remaining = track.filter { $0.observedAtUnixMs > observedAtUnixMs }
        guard remaining.count != track.count else { return }
        state.track = remaining
        try persistState()
    }

    /// Marks a stop as done; repeating it keeps the first time.
    public func enqueueCompletion(pointId: String, markedAtUnixMs: UInt64) throws {
        var marks = state.completions ?? []
        guard !marks.contains(where: { $0.pointId == pointId }) else { return }
        marks.append(PendingCompletion(pointId: pointId, markedAtUnixMs: markedAtUnixMs))
        state.completions = marks
        try persistState()
    }

    public func pendingCompletions() -> [PendingCompletion] {
        state.completions ?? []
    }

    public func removeCompletion(pointId: String, refused: Bool) throws {
        state.completions = (state.completions ?? []).filter { $0.pointId != pointId }
        if refused {
            state.completionRefused = true
        }
        try persistState()
    }

    /// True once after Control refused a mark.
    public func takeCompletionRefusal() -> Bool {
        guard state.completionRefused == true else { return false }
        state.completionRefused = nil
        try? persistState()
        return true
    }

    /// Keeps a copy of the file until Control has it; it is not read into memory.
    @discardableResult
    public func enqueueMedia(
        documentId: String,
        originalName: String,
        mimeType: String,
        source: URL,
        pointId: String? = nil,
        createdAtUnixMs: UInt64
    ) throws -> PendingMediaMetadata {
        guard documentId.range(
            of: #"^[0-9a-f]{32}$"#,
            options: .regularExpression
        ) != nil else {
            throw PendingOutboundQueueError.invalidDocumentId
        }

        if let existing = state.media.first(where: { $0.documentId == documentId }) {
            return existing
        }

        try FileManager.default.createDirectory(
            at: mediaDirectory,
            withIntermediateDirectories: true
        )

        let payloadName = "\(documentId).bin"
        let payloadURL = mediaDirectory.appending(path: payloadName)
        try? FileManager.default.removeItem(at: payloadURL)
        try FileManager.default.copyItem(at: source, to: payloadURL)

        let metadata = PendingMediaMetadata(
            documentId: documentId,
            originalName: originalName,
            mimeType: mimeType,
            pointId: pointId,
            createdAtUnixMs: createdAtUnixMs,
            payloadFile: payloadName
        )
        state.media.append(metadata)
        do {
            try persistState()
        } catch {
            try? FileManager.default.removeItem(at: payloadURL)
            state.media.removeAll { $0.documentId == documentId }
            throw error
        }
        return metadata
    }

    /// Files still to be sent. Their content stays on disk: see `mediaFile`.
    public func pendingMedia() -> [PendingMediaMetadata] {
        state.media.filter { $0.rejectedStatus == nil }
    }

    public func rejectedMedia() -> [PendingMediaMetadata] {
        state.media.filter { $0.rejectedStatus != nil }
    }

    public func mediaFile(_ item: PendingMediaMetadata) -> URL? {
        let url = mediaDirectory.appending(path: item.payloadFile)
        return FileManager.default.fileExists(atPath: url.path) ? url : nil
    }

    public func markRejected(documentId: String, status: Int) throws {
        try setRejection(documentId: documentId, status: status)
    }

    public func retryRejected(documentId: String) throws {
        try setRejection(documentId: documentId, status: nil)
    }

    private func setRejection(documentId: String, status: Int?) throws {
        guard let index = state.media.firstIndex(where: { $0.documentId == documentId }) else {
            return
        }
        state.media[index].rejectedStatus = status
        try persistState()
    }

    public func removeMedia(documentId: String) throws {
        guard let existing = state.media.first(where: { $0.documentId == documentId }) else {
            return
        }
        state.media.removeAll { $0.documentId == documentId }
        try persistState()
        try? FileManager.default.removeItem(
            at: mediaDirectory.appending(path: existing.payloadFile)
        )
    }

    /// Items waiting to be sent; refused files are listed separately.
    public func pendingCount() -> Int {
        pendingMedia().count + (state.track?.count ?? 0) + (state.completions?.count ?? 0)
    }

    private func persistState() throws {
        try FileManager.default.createDirectory(
            at: root,
            withIntermediateDirectories: true
        )
        try encoder.encode(state).write(to: metadataURL, options: .atomic)
    }
}

public enum PendingOutboundQueueError: Error, Equatable {
    case invalidDocumentId
}

/// Sends what waits in the queue. Only one round of each kind runs at a time, and
/// a large file does not hold up positions.
public actor OutboundSender {
    private var sendingLocations = false
    private var sendingMedia = false
    private var sendingCompletions = false

    public init() {}

    /// Sends positions oldest first and stops at the first failure that a later
    /// attempt can fix. Returns the last accepted position.
    @discardableResult
    public func sendLocations(
        queue: PendingOutboundQueue,
        send: @Sendable (LocationUpdate) async throws -> DriverLocation
    ) async -> DriverLocation? {
        guard !sendingLocations else { return nil }
        sendingLocations = true
        defer { sendingLocations = false }

        var accepted: DriverLocation?
        while let next = await queue.oldestLocation() {
            do {
                accepted = try await send(next)
            } catch let error as ControlAPIError {
                guard case let .http(status, _) = error,
                      DriverProblem.isPermanentRejection(status) else { break }
            } catch {
                break
            }
            do {
                try await queue.removeLocation(through: next.observedAtUnixMs)
            } catch {
                break
            }
        }
        return accepted
    }

    /// Sends marks in the order they were made. `send` gets the stop and how long
    /// ago it was marked: the clock of the phone may be wrong.
    public func sendCompletions(
        queue: PendingOutboundQueue,
        now: @Sendable () -> UInt64 = { UInt64(max(0, Date().timeIntervalSince1970 * 1000)) },
        send: @Sendable (String, UInt64) async throws -> Void
    ) async {
        guard !sendingCompletions else { return }
        sendingCompletions = true
        defer { sendingCompletions = false }

        for mark in await queue.pendingCompletions() {
            var refused = false
            let current = now()
            let ago = current > mark.markedAtUnixMs ? current - mark.markedAtUnixMs : 0
            do {
                try await send(mark.pointId, ago)
            } catch let error as ControlAPIError {
                guard case let .http(status, _) = error,
                      DriverProblem.isPermanentRejection(status) else { return }
                refused = true
            } catch {
                return
            }
            do {
                try await queue.removeCompletion(pointId: mark.pointId, refused: refused)
            } catch {
                return
            }
        }
    }

    public func sendMedia(client: any FileTransferAPI, queue: PendingOutboundQueue) async {
        guard !sendingMedia else { return }
        sendingMedia = true
        defer { sendingMedia = false }

        for item in await queue.pendingMedia() {
            guard let file = await queue.mediaFile(item) else {
                try? await queue.removeMedia(documentId: item.documentId)
                continue
            }
            do {
                try await FileTransfer.upload(api: client, item: item, file: file)
                try await queue.removeMedia(documentId: item.documentId)
            } catch let error as ControlAPIError {
                guard case let .http(status, _) = error,
                      DriverProblem.isPermanentRejection(status) else { return }
                try? await queue.markRejected(documentId: item.documentId, status: status)
            } catch {
                return
            }
        }
    }
}
