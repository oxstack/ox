package dev.ox.mobile;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;

import java.util.ArrayList;
import java.util.Base64;
import java.util.List;

/**
 * Captures the typed approval reference from a cold notification tap.
 *
 * <p>The relay's FCM message sets <code>android.notification.click_action</code>
 * to {@link #ACTION_APPROVAL} and carries the reference in
 * <code>android.data.approval_ref</code>, which the framework delivers as the
 * string extra of the same name. Only the exact action, a String extra under
 * {@link #EXTRA_APPROVAL_REF} with a canonical 43-character base64url value is
 * accepted. The optional {@link #EXTRA_PAIRING_HINT} distinguishes the exact
 * enrolled pairing. Captured ref and hint pairs are deduplicated in a bounded
 * store. This class only captures the intent.</p>
 */
public final class OXApprovalIntents {
    public static final String ACTION_APPROVAL = "dev.ox.mobile.action.APPROVAL";
    /** The FCM data key, delivered unchanged as the launch intent's extra. */
    public static final String EXTRA_APPROVAL_REF = "approval_ref";
    public static final String EXTRA_PAIRING_HINT = "pairing_hint";

    static final int REF_LENGTH = 43;
    static final int MAX_STORED = 16;

    private static final String PREFS = "ox-approval-intents";
    private static final String STORED = "refs";
    private static final Base64.Decoder REF_DECODER = Base64.getUrlDecoder();
    private static final Base64.Encoder REF_ENCODER = Base64.getUrlEncoder().withoutPadding();

    /**
     * Return zero items, a legacy ref, or a ref and its optional routing hint.
     * An empty second item means the intent carried a malformed hint.
     */
    public static String[] capture(Activity activity) {
        Intent intent = activity.getIntent();
        if (intent == null || !ACTION_APPROVAL.equals(intent.getAction())) {
            return new String[0];
        }
        String reference;
        try {
            reference = intent.getStringExtra(EXTRA_APPROVAL_REF);
        } catch (ClassCastException wrongType) {
            return new String[0];
        }
        if (!canonical(reference)) return new String[0];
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

        synchronized (OXApprovalIntents.class) {
            SharedPreferences preferences =
                    activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
            List<String> refs = stored(preferences);
            if (refs.contains(key)) return new String[0];
            refs.add(key);
            while (refs.size() > MAX_STORED) refs.remove(0);
            preferences.edit().putString(STORED, String.join("\n", refs)).commit();
            return hasHint ? new String[] { reference, hint } : new String[] { reference };
        }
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
            if (canonical(value) || (value.length() == 2 * REF_LENGTH + 1
                    && value.charAt(REF_LENGTH) == ':'
                    && canonical(value.substring(0, REF_LENGTH))
                    && canonical(value.substring(REF_LENGTH + 1)))) {
                refs.add(value);
            }
        }
        return refs;
    }

    private OXApprovalIntents() {}
}
