package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.Application;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.ScrollView;
import android.widget.TextView;

/** TalkBack access to the conversation and draft the Rust app has open. */
public final class NativeTranscript {
    private NativeTranscript() {}

    // Activity callbacks, touch exploration and the entry all run on the UI thread.
    private static Entry entry;
    private static boolean observing;

    private static final Application.ActivityLifecycleCallbacks LIFECYCLE =
            new Application.ActivityLifecycleCallbacks() {
        public void onActivityCreated(Activity ignored, Bundle state) {}
        public void onActivityStarted(Activity ignored) {}
        public void onActivityResumed(Activity activity) {
            if (ownsEntry(activity)) entry.activityResumed(true);
        }
        public void onActivityPaused(Activity activity) {
            if (ownsEntry(activity)) entry.activityResumed(false);
        }
        public void onActivityStopped(Activity ignored) {}
        public void onActivitySaveInstanceState(Activity ignored, Bundle state) {}
        public void onActivityDestroyed(Activity activity) {
            if (ownsEntry(activity)) clearEntry();
        }
    };

    private static boolean ownsEntry(Activity activity) {
        return entry != null && entry.activity == activity;
    }

    private static void clearEntry() {
        if (entry != null) {
            Entry previous = entry;
            entry = null;
            previous.dispose();
        }
    }

    public static void setEntry(Activity activity, long ticket) {
        activity.runOnUiThread(() -> {
            if (ticket == 0) {
                if (ownsEntry(activity)) clearEntry();
                return;
            }
            if (activity.isDestroyed() || activity.isFinishing()
                    || (ownsEntry(activity) && entry.ticket == ticket)) return;
            clearEntry();
            if (!observing) {
                activity.getApplication().registerActivityLifecycleCallbacks(LIFECYCLE);
                observing = true;
            }
            entry = new Entry(activity, ticket);
            entry.sync();
        });
    }

    public static void show(
            Activity activity, long ticket, long request, String[] messages, boolean limited) {
        activity.runOnUiThread(() -> {
            if (ownsEntry(activity) && entry.ticket == ticket) {
                entry.show(request, messages, limited);
            }
        });
    }

    public static void present(Activity activity, long ticket, long request, long revision,
            String draft, String notice, int attachments, boolean canSend, boolean waiting,
            boolean running) {
        activity.runOnUiThread(() -> {
            if (ownsEntry(activity) && entry.ticket == ticket
                    && entry.panel != null && entry.panel.request == request) {
                entry.panel.present(revision, draft, notice, attachments, canSend, waiting, running);
            }
        });
    }

    private static final class Entry
            implements AccessibilityManager.TouchExplorationStateChangeListener,
                       ViewTreeObserver.OnWindowFocusChangeListener {
        final Activity activity;
        final long ticket;
        final View decor;
        final AccessibilityManager accessibility;
        boolean resumed;
        boolean paused;
        long request;
        boolean requested;
        PopupWindow launcher;
        Panel panel;

        Entry(Activity activity, long ticket) {
            this.activity = activity;
            this.ticket = ticket;
            decor = activity.getWindow().getDecorView();
            accessibility = activity.getSystemService(AccessibilityManager.class);
            resumed = activity.hasWindowFocus();
            decor.getViewTreeObserver().addOnWindowFocusChangeListener(this);
            if (accessibility != null) accessibility.addTouchExplorationStateChangeListener(this);
        }

        @Override public void onWindowFocusChanged(boolean focused) {
            // AlertDialog takes window focus. Only Activity pause hides this entry.
            if (focused && !paused && !resumed) {
                resumed = true;
                sync();
            }
        }

        @Override public void onTouchExplorationStateChanged(boolean enabled) {
            sync();
        }

        void activityResumed(boolean value) {
            paused = !value;
            resumed = value;
            sync();
        }

        boolean available() {
            return entry == this && resumed && decor.isAttachedToWindow()
                && !activity.isFinishing() && !activity.isDestroyed()
                && accessibility != null && accessibility.isTouchExplorationEnabled();
        }

        void sync() {
            if (!available()) {
                hide();
                return;
            }
            if (launcher != null) return;
            Button button = new Button(activity);
            button.setText("Read");
            button.setContentDescription("Read conversation transcript");
            button.setMinimumHeight(dp(activity, 48));
            button.setOnClickListener(unused -> {
                if (available() && panel == null && !requested) {
                    requested = true;
                    nativeOpen(ticket, ++request);
                }
            });
            // NativeActivity draws its own window surface. A separate native
            // popup keeps the launcher visible without taking keyboard focus.
            PopupWindow popup = new PopupWindow(button, ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT, false);
            popup.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
            popup.setInputMethodMode(PopupWindow.INPUT_METHOD_NOT_NEEDED);
            popup.setAnimationStyle(0);
            try {
                popup.showAtLocation(decor, Gravity.TOP | Gravity.END, dp(activity, 12), dp(activity, 4));
                launcher = popup;
            } catch (WindowManager.BadTokenException ignored) {
                // The activity detached between the availability check and presentation.
            }
        }

        void show(long request, String[] messages, boolean limited) {
            if (!available() || !requested || this.request != request || panel != null) return;
            requested = false;
            panel = new Panel(this, request, messages, limited);
            panel.show();
        }

        void hide() {
            if (requested) {
                requested = false;
                nativeEvent(ticket, request, 1, CLOSED, null);
            }
            if (panel != null) panel.close();
            if (launcher != null) {
                launcher.dismiss();
                launcher = null;
            }
        }

        void dispose() {
            if (accessibility != null) accessibility.removeTouchExplorationStateChangeListener(this);
            ViewTreeObserver observer = decor.getViewTreeObserver();
            if (observer.isAlive()) observer.removeOnWindowFocusChangeListener(this);
            hide();
        }
    }

    private static final int EDITED = 0;
    private static final int SENT = 1;
    private static final int CLOSED = 2;

    private static final class Panel {
        final Entry owner;
        final Activity activity;
        final long request;
        final AlertDialog dialog;
        final ScrollView reader;
        final ScrollView composer;
        final EditText message;
        final TextView status;
        long revision;
        boolean loaded;
        boolean composing;
        boolean restoring;
        boolean sendPending;
        boolean waiting;
        boolean canSend;
        boolean running;
        int attachments;

        Panel(Entry owner, long request, String[] messages, boolean limited) {
            this.owner = owner;
            activity = owner.activity;
            this.request = request;
            LinearLayout rows = new LinearLayout(activity);
            rows.setOrientation(LinearLayout.VERTICAL);
            rows.setPadding(dp(activity, 24), 0, dp(activity, 24), dp(activity, 8));
            if (messages.length == 0) addRow(rows, "No message text is available here yet.");
            else if (limited) addRow(rows, "Showing excerpts from loaded messages.");
            for (String message : messages) addCopy(addRow(rows, message), message);

            reader = new ScrollView(activity);
            reader.addView(rows, new ScrollView.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

            LinearLayout fields = new LinearLayout(activity);
            fields.setOrientation(LinearLayout.VERTICAL);
            fields.setPadding(dp(activity, 24), dp(activity, 4), dp(activity, 24), dp(activity, 8));
            message = new EditText(activity);
            message.setHint("Message");
            message.setTextSize(16);
            message.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                    | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
            message.setImeOptions(EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
            message.setMinLines(2);
            message.setMaxLines(4);
            message.setGravity(Gravity.TOP | Gravity.START);
            message.setSaveEnabled(false);
            message.addTextChangedListener(new TextWatcher() {
                public void beforeTextChanged(CharSequence text, int start, int count, int after) {}
                public void onTextChanged(CharSequence text, int start, int before, int count) {}
                public void afterTextChanged(Editable text) {
                    if (loaded && !restoring && !waiting && !sendPending
                            && owner.panel == Panel.this && owner.available()) {
                        nativeEvent(owner.ticket, request, ++revision, EDITED, text.toString());
                        buttons();
                    }
                }
            });
            fields.addView(message, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            status = new TextView(activity);
            status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
            status.setVisibility(View.GONE);
            fields.addView(status, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            composer = new ScrollView(activity);
            composer.addView(fields);
            composer.setVisibility(View.GONE);

            FrameLayout content = new FrameLayout(activity);
            FrameLayout.LayoutParams pane = new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            content.addView(reader, pane);
            content.addView(composer, new FrameLayout.LayoutParams(pane));
            dialog = new AlertDialog.Builder(activity)
                    .setTitle("Conversation transcript")
                    .setView(content)
                    .setNegativeButton("Compose", null)
                    .setPositiveButton("Close", null)
                    .create();
            dialog.setOnDismissListener(unused -> dismiss());
        }

        void show() {
            try {
                dialog.show();
            } catch (WindowManager.BadTokenException ignored) {
                dismiss();
                return;
            }
            dialog.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_ALT_FOCUSABLE_IM);
            dialog.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
                    | WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN);
            dialog.getButton(AlertDialog.BUTTON_NEGATIVE)
                    .setOnClickListener(unused -> changePane(!composing));
            dialog.getButton(AlertDialog.BUTTON_POSITIVE)
                    .setOnClickListener(unused -> {
                        if (composing) send();
                        else close();
                    });
            buttons();
        }

        void changePane(boolean compose) {
            if (!compose) {
                activity.getSystemService(InputMethodManager.class)
                        .hideSoftInputFromWindow(message.getWindowToken(), 0);
                message.clearFocus();
            }
            composing = compose;
            reader.setVisibility(compose ? View.GONE : View.VISIBLE);
            composer.setVisibility(compose ? View.VISIBLE : View.GONE);
            dialog.setTitle(compose ? "Compose" : "Conversation transcript");
            buttons();
            if (compose) {
                message.post(() -> {
                    if (owner.panel == this && composing) {
                        message.performAccessibilityAction(
                                AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS, null);
                    }
                });
            }
        }

        void buttons() {
            Button secondary = dialog.getButton(AlertDialog.BUTTON_NEGATIVE);
            String toggle = composing ? "Read" : "Compose";
            if (!toggle.contentEquals(secondary.getText())) secondary.setText(toggle);
            secondary.setEnabled(loaded);
            Button primary = dialog.getButton(AlertDialog.BUTTON_POSITIVE);
            String action = composing ? (running ? "Steer" : "Send") : "Close";
            if (!action.contentEquals(primary.getText())) primary.setText(action);
            primary.setEnabled(!composing || canSendDraft());
        }

        boolean canSendDraft() {
            return canSend && !waiting && !sendPending
                    && (attachments > 0 || !message.getText().toString().trim().isEmpty());
        }

        void present(long accepted, String draft, String notice, int attachments,
                boolean canSend, boolean waiting, boolean running) {
            // A host event or acknowledgment for an older edit must not
            // replace text that has already changed in the field.
            if (accepted != revision) return;
            loaded = true;
            sendPending = false;
            this.canSend = canSend;
            this.attachments = attachments;
            this.waiting = waiting;
            this.running = running;
            if (!message.getText().toString().equals(draft)) {
                restoring = true;
                message.setText(draft);
                message.setSelection(message.length());
                restoring = false;
            }
            message.setEnabled(!waiting);
            String state = notice;
            if (waiting) {
                state = "Waiting for the host…";
            } else if (state.isEmpty() && !canSend) {
                state = "This conversation isn’t ready to send.";
            }
            if (attachments > 0) {
                String photos = attachments == 1 ? "1 photo attached" : attachments + " photos attached";
                state = state.isEmpty() ? photos : photos + "\n" + state;
            }
            if (!state.contentEquals(status.getText())) status.setText(state);
            status.setVisibility(state.isEmpty() ? View.GONE : View.VISIBLE);
            buttons();
        }

        void send() {
            if (!owner.available() || !canSendDraft()) return;
            String text = message.getText().toString();
            sendPending = true;
            message.setEnabled(false);
            buttons();
            nativeEvent(owner.ticket, request, ++revision, SENT, text);
        }

        TextView addRow(LinearLayout rows, String text) {
            TextView row = new TextView(activity);
            row.setText(text);
            row.setTextSize(16);
            row.setPadding(0, dp(activity, 12), 0, dp(activity, 8));
            row.setScreenReaderFocusable(true);
            rows.addView(row, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            return row;
        }

        /** Offer Copy in the screen reader's actions. The first line names who wrote it. */
        void addCopy(TextView row, String text) {
            String body = text.substring(text.indexOf('\n') + 1);
            row.setAccessibilityDelegate(new View.AccessibilityDelegate() {
                @Override public void onInitializeAccessibilityNodeInfo(
                        View host, AccessibilityNodeInfo info) {
                    super.onInitializeAccessibilityNodeInfo(host, info);
                    info.addAction(new AccessibilityNodeInfo.AccessibilityAction(
                            AccessibilityNodeInfo.ACTION_COPY, "Copy message"));
                }

                @Override public boolean performAccessibilityAction(
                        View host, int action, Bundle arguments) {
                    if (action != AccessibilityNodeInfo.ACTION_COPY) {
                        return super.performAccessibilityAction(host, action, arguments);
                    }
                    ClipboardManager clipboard = activity.getSystemService(ClipboardManager.class);
                    if (clipboard == null) return false;
                    clipboard.setPrimaryClip(ClipData.newPlainText("Message", body));
                    // Android 13 announces a copy itself. A very long message is
                    // shown shortened and ends with an ellipsis.
                    boolean shortened = body.endsWith("…");
                    if (shortened || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                        host.announceForAccessibility(shortened
                                ? "Copied the shown part of the message" : "Copied message");
                    }
                    return true;
                }
            });
        }

        void close() {
            dismiss();
            dialog.dismiss();
        }

        void dismiss() {
            if (owner.panel == this) {
                owner.panel = null;
                nativeEvent(owner.ticket, request, ++revision, CLOSED, null);
            }
        }
    }

    private static int dp(Activity activity, int units) {
        return Math.round(units * activity.getResources().getDisplayMetrics().density);
    }

    private static native void nativeOpen(long ticket, long request);
    private static native void nativeEvent(long ticket, long request, long revision, int kind, String text);
}
