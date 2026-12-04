import Foundation

/// The one thread-safe holder for the current ActivityKit push token.
///
/// A token belongs to exactly one app-started activity for one exact turn. The
/// app only hands it out through the C query `ox_live_activity_copy_push_token`;
/// it is never put in the activity state, the widget, a URL or a log. Storage is
/// keyed by the caller's `generation`, so a token that arrives late for an older
/// turn is ignored once a newer generation has begun, and nothing is served
/// after `end`.
public final class OXSessionLiveActivityTokenStore: @unchecked Sendable {
    /// The accepted length of the lower-case hex form of an APNs device token.
    /// Values outside this range are treated as unavailable rather than copied,
    /// which bounds whatever the caller asks us to write.
    public static let minimumHexLength = 64
    public static let maximumHexLength = 200

    /// The single store the bridge and the C shim share.
    public static let shared = OXSessionLiveActivityTokenStore()

    private let lock = NSLock()
    private var generation: UInt64 = 0
    private var hexBytes: [UInt8] = []

    public init() {}

    /// Make `generation` the only generation this store may answer for and drop
    /// any token from a previous one.
    public func begin(generation: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        self.generation = generation
        hexBytes.removeAll(keepingCapacity: true)
    }

    /// Forget everything. Used by the public end and by a generation that never
    /// produced an activity.
    public func clear() {
        lock.lock()
        defer { lock.unlock() }
        generation = 0
        hexBytes.removeAll(keepingCapacity: true)
    }

    /// Record `token` when it belongs to the current generation and its hex form
    /// is an accepted length. A late token from a replaced activity is dropped.
    @discardableResult
    public func store(token: Data, generation: UInt64) -> Bool {
        guard Self.isAcceptedHexLength(token.count * 2) else {
            return false
        }
        lock.lock()
        defer { lock.unlock() }
        guard generation != 0, generation == self.generation else {
            return false
        }
        hexBytes = Self.lowercaseHexBytes(token)
        return true
    }

    /// Copy the current token's lower-case hex bytes, with no trailing NUL.
    ///
    /// Returns the number of bytes copied, or 0 when `generation` is not
    /// current, no token is stored yet, or `capacity` is too small. A short
    /// buffer is left untouched.
    public func copyHex(
        generation: UInt64,
        into buffer: UnsafeMutablePointer<CChar>?,
        capacity: Int
    ) -> Int {
        lock.lock()
        defer { lock.unlock() }
        guard generation != 0, generation == self.generation,
              !hexBytes.isEmpty, let buffer, capacity >= hexBytes.count else {
            return 0
        }
        for (index, byte) in hexBytes.enumerated() {
            buffer[index] = CChar(bitPattern: byte)
        }
        return hexBytes.count
    }

    /// The stored token for `generation`, for platform-neutral tests.
    public func hex(generation: UInt64) -> String? {
        lock.lock()
        defer { lock.unlock() }
        guard generation != 0, generation == self.generation, !hexBytes.isEmpty else {
            return nil
        }
        return String(decoding: hexBytes, as: UTF8.self)
    }

    private static func isAcceptedHexLength(_ length: Int) -> Bool {
        (minimumHexLength...maximumHexLength).contains(length)
    }

    private static func lowercaseHexBytes(_ token: Data) -> [UInt8] {
        let digits: [UInt8] = Array("0123456789abcdef".utf8)
        var bytes: [UInt8] = []
        bytes.reserveCapacity(token.count * 2)
        for byte in token {
            bytes.append(digits[Int(byte >> 4)])
            bytes.append(digits[Int(byte & 0x0f)])
        }
        return bytes
    }
}
