#if os(iOS) && canImport(ActivityKit)
import ActivityKit
import Foundation

/// One reusable ActivityKit attribute type for an OX session.
///
/// Attributes are the part of a Live Activity that cannot change while it is
/// active. An optional elapsed timer anchor can be retained when a remote
/// phase update omits it. The model carries no host or session identifier.
public struct OXSessionActivityAttributes: ActivityAttributes {
    public typealias ContentState = OXSessionActivitySnapshot

    public let startedAt: Date?

    public init(startedAt: Date? = nil) {
        self.startedAt = startedAt
    }
}
#endif
