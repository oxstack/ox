package dev.ox.mobile;

import com.google.firebase.installations.FirebaseInstallations;
import com.google.firebase.messaging.FirebaseMessaging;

/**
 * The only code that starts Firebase Messaging registration.
 *
 * <p>Nothing calls these methods automatically. Every call carries the
 * monotonic operation id Rust allocated for it, and every completion echoes
 * that id back. An explicit registration first completes
 * {@link FirebaseMessaging#register()} and then reads
 * {@link FirebaseInstallations#getId()} under the same operation; the string
 * handed to Rust therefore belongs to that exact request rather than to an
 * untagged SDK callback. That value is not the legacy registration token,
 * and this class never logs it.</p>
 */
public final class OXCloudMessaging {
    static final int ERROR_API_DISABLED = 1;
    static final int ERROR_IO = 2;
    static final int ERROR_UNKNOWN = 3;

    /** Ask Firebase to register. Called explicitly by Rust. */
    public static void register(long operation) {
        try {
            FirebaseMessaging.getInstance().register().addOnCompleteListener(task -> {
                if (!task.isSuccessful()) {
                    OXCloudMessagingService.reportFailure(operation, errorCode(task.getException()));
                    return;
                }
                readInstallationId(operation);
            });
        } catch (Throwable error) {
            OXCloudMessagingService.reportFailure(operation, errorCode(error));
        }
    }

    /**
     * Read the installation id only after registration completed, under the
     * same operation. A throwable here must not escape the callback thread.
     */
    private static void readInstallationId(long operation) {
        try {
            FirebaseInstallations.getInstance().getId().addOnCompleteListener(task -> {
                if (!task.isSuccessful()) {
                    OXCloudMessagingService.reportFailure(operation, errorCode(task.getException()));
                    return;
                }
                String installationId = task.getResult();
                if (installationId == null || installationId.isEmpty()) {
                    OXCloudMessagingService.reportFailure(operation, ERROR_UNKNOWN);
                } else {
                    OXCloudMessagingService.reportRegistered(operation, installationId);
                }
            });
        } catch (Throwable error) {
            OXCloudMessagingService.reportFailure(operation, errorCode(error));
        }
    }

    /** Ask Firebase to unregister. Called explicitly by Rust. */
    public static void unregister(long operation) {
        try {
            FirebaseMessaging.getInstance().unregister().addOnCompleteListener(task -> {
                if (task.isSuccessful()) {
                    OXCloudMessagingService.reportUnregistered(operation);
                } else {
                    OXCloudMessagingService.reportFailure(operation, errorCode(task.getException()));
                }
            });
        } catch (Throwable error) {
            OXCloudMessagingService.reportFailure(operation, errorCode(error));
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