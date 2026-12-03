package dev.ox.mobile;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;

import java.util.ArrayList;
import java.util.Base64;
import java.util.List;

/**
 * Captures the typed alert launch from the launcher activity's intent.
 *
 * <p>The relay's FCM message sets <code>android.notification.click_action</code>
 * to {@link #ACTION_APPROVAL} and carries the reference in
 * <code>android.data.approval_ref</code>, which the framework delivers as the
 * string extra of the same name. A session alert instead carries
 * <code>android.data.session_ref</code>, <code>android.data.kind</code> and
 * <code>android.data.pairing_hint</code>. Only the exact action, one String
 * reference with a canonical 43-character base64url value, a known session
 * kind and, for a session, an exact pairing hint are accepted. An approval and
 * a session reference are mutually exclusive by extra presence, an approval
 * may name only an approval or question kind, and a session without its exact
 * hint is refused rather than falling back to legacy unpaired routing.
 * Captured envelopes are deduplicated in a bounded store. This class only
 * captures the launch intent; received or background messages are untouched.
 * </p>
 */
public final class OXApprovalIntents {
    public static final String ACTION_APPROVAL = "dev.ox.mobile.action.APPROVAL";
    /** The FCM data key, delivered unchanged as the launch intent's extra. */
    public static final String EXTRA_APPROVAL_REF = "approval_ref";
    public static final String EXTRA_SESSION_REF = "session_ref";
    public static final String EXTRA_KIND = "kind";
    public static final String EXTRA_PAIRING_HINT = "pairing_hint";
    /** The first returned field distinguishes a session launch envelope. */
    static final String MARKER_SESSION = "session";

    static final int REF_LENGTH = 43;
    static final int MAX_STORED = 16;

    private static final String PREFS = "ox-approval-intents";
    private static final String STORED = "refs";
    private static final Base64.Decoder REF_DECODER = Base64.getUrlDecoder();
    private static final Base64.Encoder REF_ENCODER = Base64.getUrlEncoder().withoutPadding();

    /**
     * Return zero items, a legacy approval ref, an approval ref and its
     * optional routing hint, or a session envelope.
     *
     * <p>A session envelope is <code>{@link #MARKER_SESSION}, kind, reference,
     * hint}</code>. An empty second item in an approval result means the
     * intent carried a malformed hint.</p>
     */
    public static String[] capture(Activity activity) {
        Intent intent = activity.getIntent();
        if (intent == null || !ACTION_APPROVAL.equals(intent.getAction())) {
            return new String[0];
        }
        boolean hasApproval = intent.hasExtra(EXTRA_APPROVAL_REF);
        boolean hasSession = intent.hasExtra(EXTRA_SESSION_REF);
        // Presence, not the parsed value: a wrongly typed extra of the other
        // kind still makes the envelope mixed and must be refused.
        if (hasApproval == hasSession) return new String[0];
        String approval;
        String session;
        String kind;
        try {
            approval = hasApproval ? intent.getStringExtra(EXTRA_APPROVAL_REF) : null;
            session = hasSession ? intent.getStringExtra(EXTRA_SESSION_REF) : null;
            kind = intent.getStringExtra(EXTRA_KIND);
        } catch (ClassCastException wrongType) {
            return new String[0];
        }
        if (intent.hasExtra(EXTRA_KIND) && kind == null) return new String[0];
        if (hasSession) return captureSession(activity, intent, session, kind);

        String reference = approval;
        if (!canonical(reference)) return new String[0];
        // Old FCM approval shapes may omit kind or name one of the ask kinds.
        // A session kind under an approval reference is a mixed envelope.
        if (!approvalKind(kind)) return new String[0];
        boolean hasHint = intent.hasExtra(EXTRA_PAIRING_HINT);
        String hint = null;
        if (hasHint) {
            try {
                hint = intent.getStringExtra(EXTRA_PAIRING_HINT);
            } catch (ClassCastException ignored) {
                return new String[] { reference, "" };
            }
            if (!canonical(hint)) return new String[] { reference, "" };
        }
        String key = hasHint ? reference + ":" + hint : reference;
        if (!remember(activity, key)) return new String[0];
        return hasHint ? new String[] { reference, hint } : new String[] { reference };
    }

    private static String[] captureSession(
            Activity activity, Intent intent, String reference, String kind) {
        if (!canonical(reference)) return new String[0];
        String hint;
        try {
            hint = intent.getStringExtra(EXTRA_PAIRING_HINT);
        } catch (ClassCastException wrongType) {
            return new String[0];
        }
        if (!knownKind(kind)) return new String[0];
        // A session alert opens through the signed follow-tap path, which
        // needs the exact per-pairing hint. There is no legacy fallback.
        if (!canonical(hint)) return new String[0];
        String key = MARKER_SESSION + ":" + kind + ":" + reference + ":" + hint;
        if (!remember(activity, key)) return new String[0];
        return new String[] { MARKER_SESSION, kind, reference, hint };
    }

    private static boolean remember(Activity activity, String key) {
        synchronized (OXApprovalIntents.class) {
            SharedPreferences preferences =
                    activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
            List<String> refs = stored(preferences);
            if (refs.contains(key)) return false;
            refs.add(key);
            while (refs.size() > MAX_STORED) refs.remove(0);
            preferences.edit().putString(STORED, String.join("\n", refs)).commit();
            return true;
        }
    }

    static boolean knownKind(String kind) {
        return "finished".equals(kind) || "failed".equals(kind) || "goal_reached".equals(kind);
    }

    static boolean approvalKind(String kind) {
        return kind == null || "approval".equals(kind) || "question".equals(kind);
    }

    static boolean canonical(String reference) {
        if (reference == null || reference.length() != REF_LENGTH) return false;
        try {
            // Re-encoding rejects a non-canonical spelling such as a final
            // character with nonzero padding bits, exactly like the host's
            // approval_ref::is_ref check of one 32-byte SHA-256 digest.
            byte[] digest = REF_DECODER.decode(reference);
            return digest.length == 32 && REF_ENCODER.encodeToString(digest).equals(reference);
        } catch (IllegalArgumentException malformed) {
            return false;
        }
    }

    private static List<String> stored(SharedPreferences preferences) {
        List<String> refs = new ArrayList<>();
        String raw = preferences.getString(STORED, "");
        if (raw == null || raw.isEmpty()) return refs;
        for (String value : raw.split("\n", -1)) {
            if (storedKey(value)) refs.add(value);
        }
        return refs;
    }

    private static boolean storedKey(String value) {
        if (canonical(value)) return true;
        if (value.length() == 2 * REF_LENGTH + 1
                && value.charAt(REF_LENGTH) == ':'
                && canonical(value.substring(0, REF_LENGTH))
                && canonical(value.substring(REF_LENGTH + 1))) {
            return true;
        }
        if (!value.startsWith(MARKER_SESSION + ":")) return false;
        String[] parts = value.split(":", 4);
        return parts.length == 4
                && MARKER_SESSION.equals(parts[0])
                && knownKind(parts[1])
                && canonical(parts[2])
                && canonical(parts[3]);
    }

    private OXApprovalIntents() {}
}
