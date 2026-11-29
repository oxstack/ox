package dev.ox.mobile;

import com.google.firebase.messaging.FirebaseMessagingService;

/**
 * Receives the Firebase installation ID registration callback.
 *
 * <p>The SDK invokes {@link #onRegistered(String)} only after Rust explicitly
 * called {@code FirebaseMessaging.register()}; automatic initialization stays
 * disabled in the pilot manifest. The callback value is opaque, is not a
 * legacy FCM token, and is never logged.</p>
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
    public void onRegistered(String installationId) {
        if (installationId == null || installationId.isEmpty()) return;
        try {
            nativeOnRegistered(installationId);
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    static void reportUnregistered() {
        try {
            nativeOnUnregistered();
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    static void reportFailure(int code) {
        try {
            nativeOnRegistrationFailed(code);
        } catch (UnsatisfiedLinkError ignored) {
            // See the static initializer.
        }
    }

    private static native void nativeOnRegistered(String installationId);

    private static native void nativeOnUnregistered();

    private static native void nativeOnRegistrationFailed(int code);
}
