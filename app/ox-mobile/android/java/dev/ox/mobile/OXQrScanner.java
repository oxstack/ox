package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Looper;

import java.util.concurrent.CountDownLatch;

/**
 * Bridges the Rust pairing screen to {@link OXQrScannerActivity}.
 *
 * <p>{@link #start(Activity)} is called by Rust on a worker thread and blocks
 * until the camera Activity reports exactly one result.</p>
 */
public final class OXQrScanner {
    static final int RESULT_CODE = 0;
    static final int RESULT_CANCELLED = 1;
    static final int RESULT_DENIED = 2;
    static final int RESULT_UNAVAILABLE = 3;
    static final int RESULT_FAILED = -1;

    private static final String PREFS = "ox-qr-camera";
    private static final String REQUESTED = "permission-requested";

    static final class Request {
        final CountDownLatch done = new CountDownLatch(1);
        String payload;
        int result = RESULT_FAILED;

        synchronized void complete(int result, String payload) {
            if (done.getCount() == 0) return;
            this.result = result;
            this.payload = payload;
            done.countDown();
        }
    }

    private static Request pending;

    /**
     * Run one scan. Returns {result code, payload or null}.
     *
     * <p>Never called on the UI thread: the camera Activity's lifecycle cannot
     * complete while Android's pause/resume handshake waits for the native
     * thread.</p>
     */
    public static String[] start(Activity activity) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("QR scanning must run on a worker thread");
        }

        Request current = new Request();
        synchronized (OXQrScanner.class) {
            if (pending != null) {
                return new String[] {
                    String.valueOf(RESULT_FAILED),
                    "The pairing camera is already open. Finish that scan first.",
                };
            }
            pending = current;
        }

        try {
            PackageManager packages = activity.getPackageManager();
            if (!packages.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
                return result(RESULT_UNAVAILABLE, null);
            }

            boolean granted = activity.checkSelfPermission(Manifest.permission.CAMERA)
                    == PackageManager.PERMISSION_GRANTED;
            SharedPreferences preferences =
                    activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
            if (granted) {
                // Clear any prior denial marker so a one-time ("Only this time")
                // grant can re-prompt cleanly after Android auto-revokes it.
                preferences.edit().putBoolean(REQUESTED, false).apply();
            } else {
                boolean requested = preferences.getBoolean(REQUESTED, false);
                boolean rationale = activity.shouldShowRequestPermissionRationale(
                        Manifest.permission.CAMERA);
                if (requested && !rationale) {
                    // Permanently denied; point the user to Android Settings.
                    return result(RESULT_DENIED, null);
                }
                preferences.edit().putBoolean(REQUESTED, true).commit();
            }

            activity.runOnUiThread(() -> {
                try {
                    activity.startActivity(new Intent(activity, OXQrScannerActivity.class));
                } catch (Exception error) {
                    current.complete(RESULT_FAILED,
                            "The pairing camera cannot open right now. Paste the invitation link instead.");
                }
            });

            current.done.await();
            return result(current.result, current.payload);
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
            return result(RESULT_FAILED,
                    "The pairing camera was interrupted. Paste the invitation link instead.");
        } finally {
            synchronized (OXQrScanner.class) {
                if (pending == current) pending = null;
            }
        }
    }

    /** The Activity claims the request that launched it. */
    static Request take() {
        synchronized (OXQrScanner.class) {
            return pending;
        }
    }

    private static String[] result(int code, String payload) {
        return new String[] { String.valueOf(code), payload };
    }

    private OXQrScanner() {}
}
