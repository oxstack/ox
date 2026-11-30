package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.view.WindowManager;

import java.lang.ref.WeakReference;

/** Shows a read-only result after the app checks an approval notification. */
public final class OXApprovalNotice {
    // Used only on the UI thread. The window owns the visible dialog.
    private static WeakReference<AlertDialog> visible = new WeakReference<>(null);

    private OXApprovalNotice() {}

    public static void show(Activity activity, String message) {
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) return;
            AlertDialog previous = visible.get();
            if (previous != null) previous.dismiss();

            AlertDialog dialog = new AlertDialog.Builder(activity)
                    .setTitle("Approval alert")
                    .setMessage(message)
                    .setPositiveButton(android.R.string.ok, null)
                    .create();
            try {
                dialog.show();
                visible = new WeakReference<>(dialog);
            } catch (WindowManager.BadTokenException ignored) {
                // The in-app banner carries the same message.
            }
        });
    }
}
