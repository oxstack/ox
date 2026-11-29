package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Looper;

import java.util.concurrent.CountDownLatch;

/**
 * Android 13+ notification permission state for the future settings screen.
 *
 * <p>{@link #status(Activity)} never prompts. {@link #request(Activity)}
 * blocks a worker thread while a small transparent Activity shows the system
 * prompt, then returns the same typed code to Rust. No notification is shown
 * and no Firebase call is made here.</p>
 */
public final class OXNotificationPermission {
    static final int NOT_REQUIRED = 0;
    static final int NOT_REQUESTED = 1;
    static final int GRANTED = 2;
    static final int DENIED = 3;
    static final int UNKNOWN = 4;

    private static final String PREFS = "ox-notifications";
    private static final String REQUESTED = "permission-requested";

    static final class Request {
        final CountDownLatch done = new CountDownLatch(1);
        int result = UNKNOWN;

        synchronized void complete(int result) {
            if (done.getCount() == 0) return;
            this.result = result;
            done.countDown();
        }
    }

    private static Request pending;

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
     * Ask for the permission. Must run on a worker thread: the returned code
     * arrives after Android's permission dialog completes.
     */
    public static int request(Activity activity) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("notification permission needs a worker thread");
        }
        int current = status(activity);
        if (current == NOT_REQUIRED || current == GRANTED) return current;

        Request request = new Request();
        synchronized (OXNotificationPermission.class) {
            if (pending != null) return UNKNOWN;
            pending = request;
        }

        try {
            activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                    .edit().putBoolean(REQUESTED, true).commit();
            activity.runOnUiThread(() -> {
                try {
                    activity.startActivity(new Intent(activity, OXNotificationPermissionActivity.class));
                } catch (Exception error) {
                    request.complete(UNKNOWN);
                }
            });
            request.done.await();
            return request.result;
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
            return UNKNOWN;
        } finally {
            synchronized (OXNotificationPermission.class) {
                if (pending == request) pending = null;
            }
        }
    }

    static Request take() {
        synchronized (OXNotificationPermission.class) {
            return pending;
        }
    }

    private OXNotificationPermission() {}
}
