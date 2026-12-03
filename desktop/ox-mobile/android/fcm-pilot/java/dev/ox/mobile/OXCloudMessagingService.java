package dev.ox.mobile;

import com.google.firebase.messaging.FirebaseMessagingService;
import com.google.firebase.messaging.RemoteMessage;

/**
 * Receives the Firebase Messaging service callbacks.
 *
 * <p>{@link #onRegistered(String)} is the SDK's untagged callback. The SDK
 * does not say which explicit request produced it, so it is forwarded only as
 * a diagnostic hint and never as an enrollment completion. The authoritative
 * installation id comes from {@code OXCloudMessaging.register(operation)},
 * which reads it through {@code FirebaseInstallations.getId()} under the
 * operation Rust allocated. The callback value is opaque, is not a legacy FCM
 * token, and is never logged.</p>
 */
public final class OXCloudMessagingService extends FirebaseMessagingService {
    static {
        try {
            System.loadLibrary("ox_mobile");
        } catch (Throwable ignored) {
            // The app normally loaded the library already. A missing library
            // only drops the event; it must not crash the Firebase service.
        }
    }

    @Override
    public void onMessageReceived(RemoteMessage message) {
        if (message.getNotification() == null) {
            OXApprovalNotification.show(this, message.getData(), message.getSentTime(), message.getTtl());
        }
    }

    @Override
    public void onRegistered(String installationId) {
        if (installationId == null || installationId.isEmpty()) return;
        try {
            nativeOnRegistrationHint();
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    static void reportRegistered(long operation, String installationId) {
        try {
            nativeOnRegistered(operation, installationId);
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    static void reportUnregistered(long operation) {
        try {
            nativeOnUnregistered(operation);
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    static void reportFailure(long operation, int code) {
        try {
            nativeOnRegistrationFailed(operation, code);
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    private static native void nativeOnRegistered(long operation, String installationId);

    private static native void nativeOnRegistrationHint();

    private static native void nativeOnUnregistered(long operation);

    private static native void nativeOnRegistrationFailed(long operation, int code);
}
