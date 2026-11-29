package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;

/**
 * Android 13+ notification permission state for the settings screen.
 *
 * <p>{@link #status(Activity)} never prompts. {@link #request(Activity, long)}
 * carries the monotonic operation Rust allocated, schedules one small
 * transparent Activity, returns immediately and reports the outcome through
 * {@code nativeOnResult(operation, result)}. One ticket is in flight; a stale,
 * rotated or destroyed Activity can neither complete a later prompt nor leave
 * a worker thread blocked on a prompt that never answers. A bounded timeout
 * reports {@link #UNKNOWN} under the operation that started the request.</p>
 */
public final class OXNotificationPermission {
    static final int NOT_REQUIRED = 0;
    static final int NOT_REQUESTED = 1;
    static final int GRANTED = 2;
    static final int DENIED = 3;
    static final int UNKNOWN = 4;

    static final String EXTRA_TICKET = "dev.ox.mobile.extra.PERMISSION_TICKET";
    static final long REQUEST_TIMEOUT_MS = 2 * 60 * 1000L;

    private static final String PREFS = "ox-notifications";
    private static final String REQUESTED = "permission-requested";
    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    private static long nextTicket;
    private static Request pending;

    static final class Request {
        final long ticket;
        final long operation;

        Request(long ticket, long operation) {
            this.ticket = ticket;
            this.operation = operation;
        }
    }

    static {
        try {
            System.loadLibrary("ox_mobile");
        } catch (Throwable ignored) {
            // The app normally loaded the library already. A missing library
            // only drops the event; it must not crash the settings screen.
        }
    }

    /** Read the current state without prompting. */
    public static int status(Activity activity) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            return NOT_REQUIRED;
        }
        if (activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                == PackageManager.PERMISSION_GRANTED) {
            return GRANTED;
        }
        SharedPreferences preferences =
                activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        return preferences.getBoolean(REQUESTED, false) ? DENIED : NOT_REQUESTED;
    }

    /**
     * Ask for the permission through one ticket-bound prompt under the
     * operation Rust allocated. This can be called from any thread and
     * returns without waiting for the user.
     */
    public static void request(Activity activity, long operation) {
        int current = status(activity);
        if (current == NOT_REQUIRED || current == GRANTED) {
            report(operation, current);
            return;
        }

        Request request;
        synchronized (OXNotificationPermission.class) {
            if (pending != null) {
                request = null;
            } else {
                request = new Request(++nextTicket, operation);
                pending = request;
            }
        }
        if (request == null) {
            report(operation, UNKNOWN);
            return;
        }

        if (!MAIN.postDelayed(
                () -> complete(request.ticket, UNKNOWN), REQUEST_TIMEOUT_MS)) {
            complete(request.ticket, UNKNOWN);
            return;
        }
        try {
            activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                    .edit().putBoolean(REQUESTED, true).commit();
        } catch (RuntimeException error) {
            complete(request.ticket, UNKNOWN);
            return;
        }
        activity.runOnUiThread(() -> {
            Intent intent = new Intent(activity, OXNotificationPermissionActivity.class);
            intent.putExtra(EXTRA_TICKET, request.ticket);
            try {
                activity.startActivity(intent);
            } catch (Exception error) {
                complete(request.ticket, UNKNOWN);
            }
        });
    }

    /** Whether the Activity's ticket is still the single pending request. */
    static boolean claim(long ticket) {
        synchronized (OXNotificationPermission.class) {
            return pending != null && pending.ticket == ticket;
        }
    }

    /**
     * Complete only the prompt this ticket started. A timeout, a destroyed
     * Activity, a retry and a stale result all leave a newer prompt alone.
     * The operation Rust allocated is read from the pending ticket, so the
     * completion carries the id of the request that actually started it.
     */
    static void complete(long ticket, int result) {
        long operation;
        synchronized (OXNotificationPermission.class) {
            if (pending == null || pending.ticket != ticket) return;
            operation = pending.operation;
            pending = null;
        }
        report(operation, result);
    }

    private static void report(long operation, int result) {
        // These outcomes can be decided while Rust is still in the JNI call
        // that entered request(); report after that call has returned, and do
        // every native callback from the main thread.
        MAIN.post(() -> {
            try {
                nativeOnResult(operation, result);
            } catch (UnsatisfiedLinkError ignored) {
                // See the static initializer.
            }
        });
    }

    private static native void nativeOnResult(long operation, int result);

    private OXNotificationPermission() {}
}
