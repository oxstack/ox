package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.Application;
import android.app.Dialog;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Looper;
import android.provider.Settings;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.Window;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.view.inputmethod.EditorInfo;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;

/** Accessible native pairing entry. Rust handles pairing and owns the result. */
public final class NativePairing {
    private NativePairing() {}

    public static String[] deviceIdentity(Activity activity) {
        String name = null;
        try {
            name = Settings.Global.getString(activity.getContentResolver(), Settings.Global.DEVICE_NAME);
        } catch (SecurityException ignored) {
            // Some devices restrict the setting. Build.MODEL needs no permission.
        }
        if (name == null || name.trim().isEmpty()) name = Build.MODEL;
        String version = "";
        try {
            String installed = activity.getPackageManager().getPackageInfo(activity.getPackageName(), 0).versionName;
            if (installed != null) version = installed;
        } catch (PackageManager.NameNotFoundException ignored) {
            // The label and platform still identify the pairing.
        }
        return new String[] {name, version};
    }

    @SuppressWarnings("deprecation") // The long version code needs API 28.
    public static String appBuild(Activity activity) {
        try {
            return Integer.toString(
                activity.getPackageManager().getPackageInfo(activity.getPackageName(), 0).versionCode
            );
        } catch (PackageManager.NameNotFoundException ignored) {
            return "";
        }
    }

    // All state below is read and updated only on Android's UI thread.
    private static Entry entry;
    private static AlertDialog form;
    private static Activity formActivity;
    private static long formEntry;
    private static boolean watching;

    private static final Application.ActivityLifecycleCallbacks LIFECYCLE =
            new Application.ActivityLifecycleCallbacks() {
        public void onActivityCreated(Activity ignored, Bundle state) {}
        public void onActivityStarted(Activity ignored) {}
        public void onActivityResumed(Activity activity) {
            if (ownsEntry(activity)) entry.setResumed(true);
        }
        public void onActivityPaused(Activity activity) {
            if (ownsEntry(activity)) entry.setResumed(false);
        }
        public void onActivityStopped(Activity activity) {
            if (formActivity == activity && form != null) form.dismiss();
        }
        public void onActivitySaveInstanceState(Activity ignored, Bundle state) {}
        public void onActivityDestroyed(Activity activity) {
            if (ownsEntry(activity)) clearEntry();
            if (formActivity == activity && form != null) form.dismiss();
        }
    };

    private static void observe(Activity activity) {
        if (!watching) {
            activity.getApplication().registerActivityLifecycleCallbacks(LIFECYCLE);
            watching = true;
        }
    }

    private static boolean ownsEntry(Activity activity) {
        return entry != null && entry.activity == activity;
    }

    private static void clearEntry() {
        Entry previous = entry;
        entry = null;
        if (previous != null) {
            previous.dispose();
            if (formEntry == previous.ticket && form != null) form.dismiss();
        }
    }

    public static void setEntry(Activity activity, long ticket) {
        activity.runOnUiThread(() -> {
            if (ticket == 0) {
                if (ownsEntry(activity)) clearEntry();
                return;
            }
            if (activity.isFinishing() || activity.isDestroyed()) return;
            if (ownsEntry(activity) && entry.ticket == ticket) return;
            clearEntry();
            observe(activity);
            entry = new Entry(activity, ticket);
            entry.sync();
        });
    }

    private static final class Entry
            implements AccessibilityManager.TouchExplorationStateChangeListener,
                       ViewTreeObserver.OnWindowFocusChangeListener {
        final Activity activity;
        final long ticket;
        final AccessibilityManager accessibility;
        final View decor;
        private boolean resumed;
        private boolean dismissed;
        private Dialog dialog;

        Entry(Activity activity, long ticket) {
            this.activity = activity;
            this.ticket = ticket;
            accessibility = activity.getSystemService(AccessibilityManager.class);
            decor = activity.getWindow().getDecorView();
            resumed = activity.hasWindowFocus();
            decor.getViewTreeObserver().addOnWindowFocusChangeListener(this);
            if (accessibility != null) accessibility.addTouchExplorationStateChangeListener(this);
        }

        @Override public void onWindowFocusChanged(boolean focused) {
            // The launcher's own window moves focus off the original surface.
            // Activity callbacks own the transition to the background.
            if (focused) setResumed(true);
        }

        @Override public void onTouchExplorationStateChanged(boolean enabled) {
            if (!enabled) dismissed = false;
            sync();
        }

        void setResumed(boolean value) {
            resumed = value;
            sync();
        }

        boolean available() {
            return entry == this && resumed && !dismissed
                && !activity.isFinishing() && !activity.isDestroyed()
                && decor.isAttachedToWindow()
                && accessibility != null && accessibility.isTouchExplorationEnabled();
        }

        void sync() {
            if (!available()) {
                hide();
                return;
            }
            if (dialog != null || form != null) return;
            // NativeActivity owns its surface. Use a separate app dialog
            // window so the platform actually draws this focusable button.
            Dialog launcher = new Dialog(activity);
            launcher.requestWindowFeature(Window.FEATURE_NO_TITLE);
            launcher.setCanceledOnTouchOutside(false);
            Button button = new Button(activity);
            button.setText("Pair with OX host");
            button.setMinimumHeight(dp(activity, 48));
            button.setOnClickListener(unused -> {
                if (available() && form == null) nativeOpenEntry(ticket);
            });
            launcher.setContentView(button);
            Window window = launcher.getWindow();
            if (window == null) return;
            window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
            window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
            window.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
            window.setLayout(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            window.setGravity(Gravity.BOTTOM | Gravity.END);
            WindowManager.LayoutParams params = window.getAttributes();
            params.x = dp(activity, 12);
            params.y = dp(activity, 12);
            window.setAttributes(params);
            launcher.setOnDismissListener(unused -> {
                if (dialog == launcher) {
                    dialog = null;
                    dismissed = true;
                }
            });
            dialog = launcher;
            try {
                launcher.show();
            } catch (WindowManager.BadTokenException ignored) {
                dialog = null;
            }
        }

        private void hide() {
            Dialog shown = dialog;
            dialog = null;
            if (shown != null) shown.dismiss();
        }

        void dispose() {
            if (accessibility != null) accessibility.removeTouchExplorationStateChangeListener(this);
            ViewTreeObserver observer = decor.getViewTreeObserver();
            if (observer.isAlive()) observer.removeOnWindowFocusChangeListener(this);
            hide();
        }
    }

    public static String[] prompt(Activity activity, long ticket) {
        if (Looper.myLooper() == Looper.getMainLooper()) return null;
        CompletableFuture<String[]> result = new CompletableFuture<>();
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed() || form != null
                    || (ticket != 0 && (!ownsEntry(activity) || entry.ticket != ticket
                        || !entry.available()))) {
                result.complete(null);
                return;
            }
            observe(activity);
            LinearLayout fields = new LinearLayout(activity);
            fields.setOrientation(LinearLayout.VERTICAL);
            int padding = Math.round(24 * activity.getResources().getDisplayMetrics().density);
            fields.setPadding(padding, padding / 2, padding, 0);
            EditText host = field(activity, fields, "Host address or invitation link",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
            EditText code = field(activity, fields, "Pairing code",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
            TextView help = new TextView(activity);
            help.setText("Leave the code blank for an invitation link or an open pairing window.");
            help.setPadding(0, padding / 3, 0, 0);
            fields.addView(help);
            ScrollView scroll = new ScrollView(activity);
            scroll.addView(fields);

            AlertDialog dialog = new AlertDialog.Builder(activity)
                .setTitle("Pair with OX host")
                .setView(scroll)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Pair", null)
                .create();
            dialog.setOnDismissListener(unused -> {
                if (form == dialog) {
                    form = null;
                    formActivity = null;
                    formEntry = 0;
                }
                host.getText().clear();
                code.getText().clear();
                result.complete(null);
                if (ownsEntry(activity)) entry.sync();
            });
            form = dialog;
            formActivity = activity;
            formEntry = ticket;
            try {
                dialog.show();
            } catch (WindowManager.BadTokenException ignored) {
                form = null;
                formActivity = null;
                formEntry = 0;
                result.complete(null);
                return;
            }
            if (dialog.getWindow() != null) {
                dialog.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
            }
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(unused -> {
                String address = host.getText().toString().trim();
                if (address.isEmpty()) {
                    String message = "Enter a host address or paste an invitation link.";
                    host.setError(message);
                    host.announceForAccessibility(message);
                    host.requestFocus();
                    return;
                }
                result.complete(new String[] { address, code.getText().toString() });
                dialog.dismiss();
            });
        });
        try {
            return result.get();
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
            return null;
        } catch (ExecutionException error) {
            return null;
        }
    }

    public static void showError(Activity activity, String message) {
        activity.runOnUiThread(() -> {
            if (!activity.isFinishing() && !activity.isDestroyed()) {
                try {
                    new AlertDialog.Builder(activity)
                        .setTitle("Pairing failed")
                        .setMessage(message)
                        .setPositiveButton("OK", null)
                        .show();
                } catch (WindowManager.BadTokenException ignored) {
                    // Rust still shows the pairing error on the Pair screen.
                }
            }
        });
    }

    private static EditText field(Activity activity, LinearLayout fields, String label, int type) {
        TextView title = new TextView(activity);
        title.setText(label);
        EditText edit = new EditText(activity);
        edit.setId(View.generateViewId());
        edit.setSingleLine(true);
        edit.setInputType(type);
        edit.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        edit.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        edit.setSaveEnabled(false);
        title.setLabelFor(edit.getId());
        fields.addView(title);
        fields.addView(edit);
        return edit;
    }

    private static int dp(Activity activity, int value) {
        return Math.round(value * activity.getResources().getDisplayMetrics().density);
    }

    private static native void nativeOpenEntry(long ticket);
}
