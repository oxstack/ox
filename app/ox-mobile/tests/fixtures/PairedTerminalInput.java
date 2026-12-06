package dev.ox.mobile;

import android.app.Activity;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/** Invokes the focused GPUI input proxy the way a software keyboard does. */
public final class PairedTerminalInput {
    public static void commit(Activity activity, boolean first) {
        activity.runOnUiThread(() -> {
            View focused = activity.getCurrentFocus();
            InputConnection input = focused == null
                    ? null : focused.onCreateInputConnection(new EditorInfo());
            if (input == null) {
                throw new IllegalStateException("The terminal keyboard input proxy is not focused");
            }
            if (first) {
                input.commitText("ox7", 1);
                input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ENTER));
            } else {
                input.commitText("q", 1);
            }
        });
    }
}
