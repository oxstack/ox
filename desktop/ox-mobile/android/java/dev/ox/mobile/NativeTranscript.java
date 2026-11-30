package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.Application;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.ScrollView;
import android.widget.TextView;

/** Read-only access to a snapshot of the conversation the Rust app has open. */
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
        AlertDialog dialog;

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
                if (available() && dialog == null && !requested) {
                    requested = nativeOpen(ticket, ++request);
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
            if (!available() || !requested || this.request != request || dialog != null) return;
            requested = false;
            LinearLayout rows = new LinearLayout(activity);
            rows.setOrientation(LinearLayout.VERTICAL);
            rows.setPadding(dp(activity, 24), 0, dp(activity, 24), dp(activity, 8));
            if (messages.length == 0) addRow(rows, "No message text is available here yet.");
            if (limited) addRow(rows, "Showing excerpts from loaded messages.");
            for (String message : messages) addRow(rows, message);

            ScrollView scroll = new ScrollView(activity);
            scroll.addView(rows, new ScrollView.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            AlertDialog shown = new AlertDialog.Builder(activity)
                    .setTitle("Conversation transcript")
                    .setView(scroll)
                    .setPositiveButton("Close", null)
                    .create();
            shown.setOnDismissListener(unused -> {
                if (dialog == shown) dialog = null;
            });
            dialog = shown;
            try {
                shown.show();
            } catch (WindowManager.BadTokenException ignored) {
                dialog = null;
            }
        }

        void addRow(LinearLayout rows, String text) {
            TextView row = new TextView(activity);
            row.setText(text);
            row.setTextSize(16);
            row.setPadding(0, dp(activity, 12), 0, dp(activity, 8));
            row.setScreenReaderFocusable(true);
            rows.addView(row, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        }

        void hide() {
            requested = false;
            AlertDialog shown = dialog;
            dialog = null;
            if (shown != null) shown.dismiss();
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

    private static int dp(Activity activity, int units) {
        return Math.round(units * activity.getResources().getDisplayMetrics().density);
    }

    private static native boolean nativeOpen(long ticket, long request);
}
