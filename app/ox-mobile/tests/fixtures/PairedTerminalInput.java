package dev.ox.mobile;

import android.app.Activity;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/** Invokes the focused GPUI input proxy the way a software keyboard does. */
public final class PairedTerminalInput {
    /** Commits `text`, or presses a key for Return and Backspace. */
    public static void type(Activity activity, String text) {
        activity.runOnUiThread(() -> {
            InputConnection input = connection(activity);
            if (text.equals("\n")) {
                input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ENTER));
            } else if (text.equals("\b")) {
                input.deleteSurroundingText(1, 0);
            } else {
                input.commitText(text, 1);
            }
        });
    }

    private static InputConnection connection(Activity activity) {
        View focused = activity.getCurrentFocus();
        InputConnection input = focused == null
                ? null : focused.onCreateInputConnection(new EditorInfo());
        if (input == null) {
            throw new IllegalStateException("The terminal keyboard input proxy is not focused");
        }
        return input;
    }

    public static void commit(Activity activity, boolean first) {
        activity.runOnUiThread(() -> {
            InputConnection input = connection(activity);
            if (first) {
                input.commitText("ox7", 1);
                input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ENTER));
            } else {
                input.commitText("q", 1);
            }
        });
    }
}
