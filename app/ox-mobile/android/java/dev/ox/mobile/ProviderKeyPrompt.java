package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.Application;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.text.method.PasswordTransformationMethod;
import android.util.TypedValue;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/**
 * Native password entry for a provider API key.
 *
 * <p>The GPUI text field goes through the ordinary Android input method, which
 * can offer personalized learning, suggestions or autofill for a masked field.
 * Those features send the typed value to the keyboard or an autofill provider,
 * so this dialog uses a native password {@link EditText} with learning,
 * suggestions and autofill turned off. Typing and pasting still work.</p>
 *
 * <p>The value is read once, on submit, and passed to Rust through
 * {@link #nativeFinish(long, String)}. It is never logged, written to the
 * clipboard or stored. Closing the dialog clears the field. Rust presents one
 * prompt at a time, so there is a single active dialog; only that dialog is
 * closed.</p>
 */
public final class ProviderKeyPrompt {
    private static final int MAX_KEY_CHARS = 8192;
    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    /** Only touched on the Android UI thread. */
    private static Prompt active;
    private static boolean lifecycleRegistered;

    /**
     * Activity destruction cancels the prompt so Rust never waits for a dialog
     * whose window is gone. Backgrounding the app leaves the field alone:
     * switching to a password manager to copy a key is normal, and the window
     * keeps the typed text.
     */
    private static final Application.ActivityLifecycleCallbacks LIFECYCLE =
            new Application.ActivityLifecycleCallbacks() {
                @Override
                public void onActivityCreated(Activity activity, Bundle state) {}

                @Override
                public void onActivityStarted(Activity activity) {}

                @Override
                public void onActivityResumed(Activity activity) {}

                @Override
                public void onActivityPaused(Activity activity) {}

                @Override
                public void onActivityStopped(Activity activity) {}

                @Override
                public void onActivitySaveInstanceState(Activity activity, Bundle state) {}

                @Override
                public void onActivityDestroyed(Activity activity) {
                    cancelOwnedBy(activity);
                }
            };

    private ProviderKeyPrompt() {}

    /**
     * Show the prompt for one ticket. Called by Rust on the GPUI thread; the
     * dialog is created by {@code activity.runOnUiThread}.
     */
    public static void present(final Activity activity, final long ticket,
                               final String title, final String detail) {
        activity.runOnUiThread(() -> show(activity, ticket, title, detail));
    }

    /**
     * Close the prompt for {@code ticket} without reporting a result. This is
     * the caller's programmatic close, so it must not pretend the operator
     * cancelled. A different ticket is left alone.
     */
    public static void dismiss(final long ticket) {
        MAIN.post(() -> {
            Prompt prompt = active;
            if (prompt != null && prompt.ticket == ticket) {
                active = null;
                prompt.closeQuietly();
            }
        });
    }

    private static void show(Activity activity, long ticket, String title, String detail) {
        if (ticket <= 0) {
            return;
        }
        registerLifecycle(activity);

        // Rust permits one prompt globally. A repeated present replaces the
        // stale dialog quietly; the new ticket reports its own result.
        Prompt previous = active;
        active = null;
        if (previous != null) {
            previous.closeQuietly();
        }

        if (activity.isFinishing() || activity.isDestroyed()) {
            nativeFinish(ticket, null);
            return;
        }

        EditText input = buildInput(activity);
        input.setContentDescription("API key");
        LinearLayout body = new LinearLayout(activity);
        body.setOrientation(LinearLayout.VERTICAL);
        int pad = dp(activity, 20);
        body.setPadding(pad, dp(activity, 12), pad, dp(activity, 4));
        if (detail != null && !detail.isEmpty()) {
            TextView text = new TextView(activity);
            text.setText(detail);
            text.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
            text.setPadding(0, 0, 0, dp(activity, 12));
            body.addView(text, matchWrap());
        }
        body.addView(input, matchWrap());
        ScrollView scroll = new ScrollView(activity);
        scroll.addView(body);

        AlertDialog.Builder builder = new AlertDialog.Builder(activity)
                .setTitle(title == null ? "" : title)
                .setView(scroll)
                .setPositiveButton("Save key", null)
                .setNegativeButton("Cancel", null)
                .setCancelable(true);

        final AlertDialog dialog;
        try {
            dialog = builder.create();
        } catch (RuntimeException error) {
            nativeFinish(ticket, null);
            return;
        }

        Prompt prompt = new Prompt(ticket, activity, dialog, input);
        active = prompt;
        dialog.setOnDismissListener(ignored -> prompt.onDismissed());
        dialog.setOnShowListener(ignored -> {
            final View positive = dialog.getButton(AlertDialog.BUTTON_POSITIVE);
            if (positive != null) {
                positive.setEnabled(input.getText().length() > 0);
                positive.setOnClickListener(view -> prompt.submit());
            }
            input.addTextChangedListener(new TextWatcher() {
                @Override
                public void beforeTextChanged(CharSequence text, int start, int count, int after) {}

                @Override
                public void onTextChanged(CharSequence text, int start, int before, int count) {
                    if (positive != null) {
                        positive.setEnabled(text.length() > 0);
                    }
                }

                @Override
                public void afterTextChanged(Editable text) {}
            });
            input.setOnEditorActionListener((view, action, event) -> {
                if (action == EditorInfo.IME_ACTION_DONE) {
                    prompt.submit();
                    return true;
                }
                return false;
            });
            input.requestFocus();
        });

        if (dialog.getWindow() != null) {
            dialog.getWindow().setSoftInputMode(
                    WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE);
        }
        try {
            dialog.show();
        } catch (RuntimeException error) {
            if (active == prompt) {
                active = null;
            }
            prompt.closeQuietly();
            nativeFinish(ticket, null);
        }
    }

    private static EditText buildInput(Activity activity) {
        EditText input = new EditText(activity);
        input.setSingleLine(true);
        input.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_VARIATION_PASSWORD
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        input.setImeOptions(EditorInfo.IME_ACTION_DONE
                | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        input.setTransformationMethod(PasswordTransformationMethod.getInstance());
        input.setHint("API key");
        // Keep the key out of autofill and out of saved instance state.
        input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        input.setSaveEnabled(false);
        return input;
    }

    private static void registerLifecycle(Activity activity) {
        if (lifecycleRegistered) {
            return;
        }
        lifecycleRegistered = true;
        activity.getApplication().registerActivityLifecycleCallbacks(LIFECYCLE);
    }

    private static void cancelOwnedBy(Activity activity) {
        Prompt prompt = active;
        if (prompt != null && prompt.activity == activity) {
            active = null;
            prompt.cancelFromLifecycle();
        }
    }

    private static LinearLayout.LayoutParams matchWrap() {
        return new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
    }

    private static int dp(Activity activity, int value) {
        return Math.round(value * activity.getResources().getDisplayMetrics().density);
    }

    private static final class Prompt {
        final long ticket;
        final Activity activity;
        final AlertDialog dialog;
        final EditText input;
        boolean reported;

        Prompt(long ticket, Activity activity, AlertDialog dialog, EditText input) {
            this.ticket = ticket;
            this.activity = activity;
            this.dialog = dialog;
            this.input = input;
        }

        /** Clear without turning the text into a String. */
        void clearInput() {
            input.getText().clear();
        }

        /** Exactly one result per prompt: true for the call that reports it. */
        boolean claim() {
            if (reported) {
                return false;
            }
            reported = true;
            return true;
        }

        void release() {
            if (active == this) {
                active = null;
            }
        }

        void submit() {
            Editable text = input.getText();
            int length = text.length();
            if (length == 0) {
                return;
            }
            if (length > MAX_KEY_CHARS) {
                // Do not truncate a paste; let the operator shorten it.
                input.setError("API keys can be at most " + MAX_KEY_CHARS + " characters");
                return;
            }
            String value = text.toString();
            text.clear();
            if (!claim()) {
                return;
            }
            release();
            try {
                if (dialog.isShowing()) {
                    dialog.dismiss();
                }
            } catch (RuntimeException ignored) {
                // The value is already read; still report it.
            }
            nativeFinish(ticket, value);
        }

        /** Back, an outside tap or the negative button. */
        void onDismissed() {
            clearInput();
            release();
            if (claim()) {
                nativeFinish(ticket, null);
            }
        }

        /** The caller released this ticket; do not report a result. */
        void closeQuietly() {
            if (!claim()) {
                return;
            }
            clearInput();
            release();
            try {
                if (dialog.isShowing()) {
                    dialog.dismiss();
                }
            } catch (RuntimeException ignored) {
                // Nothing to report; the caller already released this ticket.
            }
        }

        /** The owning Activity is gone; report the cancellation Rust waits for. */
        void cancelFromLifecycle() {
            if (!claim()) {
                return;
            }
            clearInput();
            try {
                if (dialog.isShowing()) {
                    dialog.dismiss();
                }
            } catch (RuntimeException ignored) {
                // The window may already be detached during teardown.
            }
            nativeFinish(ticket, null);
        }
    }

    private static native void nativeFinish(long ticket, String value);
}
