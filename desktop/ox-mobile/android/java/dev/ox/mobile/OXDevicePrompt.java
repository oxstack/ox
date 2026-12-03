package dev.ox.mobile;

import android.app.Activity;
import android.content.Intent;

/**
 * The Rust-to-Android device-owner authentication bridge.
 *
 * <p>Rust calls {@link #start(Activity, long, int)} once for one protected
 * operation. This class starts the non-exported
 * {@link OXDevicePromptActivity}, which presents the Android system prompt
 * and reports exactly one result through
 * {@code nativeResult(long request, int result)}:</p>
 *
 * <ul>
 *   <li>{@link #RESULT_ALLOWED}: the system accepted the device owner.</li>
 *   <li>{@link #RESULT_CANCELLED}: the user or the system cancelled.</li>
 *   <li>{@link #RESULT_UNAVAILABLE}: no device lock or unsupported prompt.</li>
 *   <li>{@link #RESULT_DENIED}: authentication failed or a request was
 *       invalid.</li>
 * </ul>
 *
 * <p>There is no persistent authorization and no app-drawn PIN. Only the
 * exact request currently held here can complete, so a stale Activity, a
 * recreated process or an invalid id cannot turn into an allow.</p>
 */
public final class OXDevicePrompt {
    static final int RESULT_ALLOWED = 0;
    static final int RESULT_CANCELLED = 1;
    static final int RESULT_UNAVAILABLE = 2;
    static final int RESULT_DENIED = 3;

    static final String EXTRA_REQUEST = "dev.ox.mobile.DEVICE_REQUEST";
    static final String EXTRA_REASON = "dev.ox.mobile.DEVICE_REASON";

    private static final Object LOCK = new Object();

    /** Only touched on the Android UI thread. */
    private static Request pending;

    static final class Request {
        final long request;
        final int reason;
        boolean launched;
        boolean done;

        Request(long request, int reason) {
            this.request = request;
            this.reason = reason;
        }
    }

    private OXDevicePrompt() {}

    /**
     * Ask for one system authentication. Called by Rust on the GPUI thread;
     * the Activity launch is moved to the UI thread.
     */
    public static void start(Activity activity, long request, int reason) {
        if (activity == null) {
            nativeResult(request, RESULT_UNAVAILABLE);
            return;
        }
        activity.runOnUiThread(() -> launch(activity, request, reason));
    }

    private static void launch(Activity activity, long request, int reason) {
        if (request <= 0 || reason < 0 || reason > 3) {
            nativeResult(request, RESULT_DENIED);
            return;
        }
        if (activity.isFinishing() || activity.isDestroyed()) {
            nativeResult(request, RESULT_UNAVAILABLE);
            return;
        }

        Request opened = new Request(request, reason);
        boolean busy;
        synchronized (LOCK) {
            busy = pending != null;
            if (!busy) {
                pending = opened;
            }
        }
        if (busy) {
            // One prompt at a time. Never disturb the prompt already shown.
            nativeResult(request, RESULT_DENIED);
            return;
        }

        Intent intent = new Intent(activity, OXDevicePromptActivity.class);
        intent.putExtra(EXTRA_REQUEST, request);
        intent.putExtra(EXTRA_REASON, reason);
        try {
            activity.startActivity(intent);
        } catch (RuntimeException error) {
            complete(opened, RESULT_UNAVAILABLE);
        }
    }

    /** The Activity claims the request that launched it. */
    static Request take(long request, int reason) {
        synchronized (LOCK) {
            Request current = pending;
            if (current == null || current.done || current.request != request
                    || current.reason != reason) {
                return null;
            }
            return current;
        }
    }

    /**
     * Report one result and clear the request. A second call, a different
     * request, or a result arriving after the Activity is gone does nothing.
     * The Activity owns its own finish; a failed launch has no Activity.
     */
    static void complete(Request selected, int result) {
        if (selected == null) {
            return;
        }
        synchronized (LOCK) {
            if (pending != selected || selected.done) {
                return;
            }
            selected.done = true;
            pending = null;
        }
        nativeResult(selected.request, result);
    }

    private static native void nativeResult(long request, int result);
}
