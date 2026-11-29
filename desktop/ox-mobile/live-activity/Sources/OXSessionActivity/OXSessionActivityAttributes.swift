#if os(iOS) && canImport(ActivityKit)
import ActivityKit

/// One reusable ActivityKit attribute type for an OX session.
///
/// Attributes are the part of a Live Activity that cannot change while it is
/// active. They are empty on purpose: the only changing data lives in
/// `OXSessionActivitySnapshot`. The activity identifier ActivityKit generates
/// is not stored in the state, displayed or persisted by this prototype. There
/// is no host or session ID in the model.
public struct OXSessionActivityAttributes: ActivityAttributes {
    public typealias ContentState = OXSessionActivitySnapshot

    public init() {}
}
#endif
