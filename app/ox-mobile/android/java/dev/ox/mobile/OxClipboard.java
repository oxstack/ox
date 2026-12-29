package dev.ox.mobile;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Context;
import android.net.Uri;
import android.text.TextUtils;

/** What OX needs from the system clipboard beyond plain text. */
public final class OxClipboard {
    private OxClipboard() {}

    /** When the current clip was copied, or 0. This does not read the clip. */
    public static long stamp(Activity activity) {
        ClipboardManager clipboard = manager(activity);
        ClipDescription description =
                clipboard == null ? null : clipboard.getPrimaryClipDescription();
        return description == null ? 0 : description.getTimestamp();
    }

    /** The copied image, or null when the clipboard holds text or no image. */
    static Uri image(Activity activity) {
        ClipboardManager clipboard = manager(activity);
        if (clipboard == null) return null;
        ClipDescription description = clipboard.getPrimaryClipDescription();
        if (description == null || !description.hasMimeType("image/*")) return null;
        ClipData clip = clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        ClipData.Item item = clip.getItemAt(0);
        Uri uri = item.getUri();
        return TextUtils.isEmpty(item.getText()) && uri != null
                && ContentResolver.SCHEME_CONTENT.equals(uri.getScheme()) ? uri : null;
    }

    private static ClipboardManager manager(Activity activity) {
        return (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
    }
}
