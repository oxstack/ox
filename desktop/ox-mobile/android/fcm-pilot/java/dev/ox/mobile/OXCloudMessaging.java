package dev.ox.mobile;

import com.google.firebase.messaging.FirebaseMessaging;

/**
 * The only code that starts Firebase Messaging registration.
 *
 * <p>Nothing calls these methods automatically. The Java service receives the
 * Firebase installation ID and forwards it to Rust through JNI. That value is
 * not the legacy registration token, and this class never logs it.</p>
 */
public final class OXCloudMessaging {
    static final int ERROR_API_DISABLED = 1;
    static final int ERROR_IO = 2;
    static final int ERROR_UNKNOWN = 3;

    /** Ask Firebase to register. Called explicitly by Rust. */
    public static void register() {
        try {
            FirebaseMessaging.getInstance().register().addOnCompleteListener(task -> {
                if (!task.isSuccessful()) {
                    OXCloudMessagingService.reportFailure(errorCode(task.getException()));
                }
            });
        } catch (Throwable error) {
            OXCloudMessagingService.reportFailure(errorCode(error));
        }
    }

    /** Ask Firebase to unregister. Called explicitly by Rust. */
    public static void unregister() {
        try {
            FirebaseMessaging.getInstance().unregister().addOnCompleteListener(task -> {
                if (task.isSuccessful()) {
                    OXCloudMessagingService.reportUnregistered();
                } else {
                    OXCloudMessagingService.reportFailure(errorCode(task.getException()));
                }
            });
        } catch (Throwable error) {
            OXCloudMessagingService.reportFailure(errorCode(error));
        }
    }

    private static int errorCode(Throwable error) {
        if (error == null) return ERROR_UNKNOWN;
        if (error instanceof IllegalStateException) return ERROR_API_DISABLED;
        if (error instanceof java.io.IOException) return ERROR_IO;
        return ERROR_UNKNOWN;
    }

    private OXCloudMessaging() {}
}
