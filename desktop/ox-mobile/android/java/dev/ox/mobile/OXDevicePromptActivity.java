package dev.ox.mobile;

import android.app.Activity;
import android.app.KeyguardManager;
import android.content.Context;
import android.content.Intent;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.window.OnBackInvokedDispatcher;

/**
 * One non-exported system device-owner prompt.
 *
 * <p>The Activity has no window content of its own. It presents Android's
 * BiometricPrompt with a strong biometric or the device credential on API 30
 * and newer, or the system confirm-device-credential Activity on API 28 and
 * 29. It never draws a PIN field and never stores an authorization.</p>
 *
 * <p>Exactly one result reaches Rust, and only a system success reports
 * {@link OXDevicePrompt#RESULT_ALLOWED}. A recreated process, an invalid or
 * stale request id, Back, or a destroyed Activity reports cancellation or is
 * ignored rather than allowing the operation.</p>
 */
public final class OXDevicePromptActivity extends Activity {
    private static final int REQUEST_CREDENTIAL = 9410;
    // Platform BiometricPrompt has no public constant for the negative button
    // (AndroidX calls it ERROR_NEGATIVE_BUTTON). A cancel button on the system
    // credential fallback reports this code.
    private static final int ERROR_NEGATIVE_BUTTON = 13;

    private OXDevicePrompt.Request request;
    private CancellationSignal cancellation;
    private boolean credentialLaunched;
    private boolean finished;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        long id = getIntent().getLongExtra(OXDevicePrompt.EXTRA_REQUEST, 0);
        int reason = getIntent().getIntExtra(OXDevicePrompt.EXTRA_REASON, -1);
        OXDevicePrompt.Request current = OXDevicePrompt.take(id, reason);

        if (state != null) {
            // A restored Activity has no live Rust request. If this process
            // still holds the lease, fail closed instead of presenting again.
            if (current != null) {
                request = current;
                finishWith(OXDevicePrompt.RESULT_CANCELLED);
            } else {
                finish();
            }
            return;
        }
        if (current == null || current.launched) {
            // Missing, stale or replayed Activity launch. Never allow.
            if (current != null) {
                request = current;
                finishWith(OXDevicePrompt.RESULT_CANCELLED);
            } else {
                finish();
            }
            return;
        }

        request = current;
        current.launched = true;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            BackApi33.register(this);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            BiometricApi30.authenticate(this, current.reason);
        } else {
            authenticateWithKeyguard(current.reason);
        }
    }

    @SuppressWarnings("deprecation")
    private void authenticateWithKeyguard(int reason) {
        KeyguardManager keyguard =
                (KeyguardManager) getSystemService(Context.KEYGUARD_SERVICE);
        if (keyguard == null || !keyguard.isDeviceSecure()) {
            finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
            return;
        }
        String explanation = reasonText(reason);
        if (explanation == null) {
            finishWith(OXDevicePrompt.RESULT_DENIED);
            return;
        }
        Intent intent;
        try {
            intent = keyguard.createConfirmDeviceCredentialIntent("OX Mobile", explanation);
        } catch (RuntimeException error) {
            finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
            return;
        }
        if (intent == null) {
            finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
            return;
        }
        credentialLaunched = true;
        try {
            startActivityForResult(intent, REQUEST_CREDENTIAL);
        } catch (RuntimeException error) {
            credentialLaunched = false;
            finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
        }
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code != REQUEST_CREDENTIAL || !credentialLaunched) {
            return;
        }
        credentialLaunched = false;
        if (result == RESULT_OK) {
            finishWith(OXDevicePrompt.RESULT_ALLOWED);
        } else if (result == RESULT_CANCELED) {
            finishWith(OXDevicePrompt.RESULT_CANCELLED);
        } else {
            finishWith(OXDevicePrompt.RESULT_DENIED);
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        finishWith(OXDevicePrompt.RESULT_CANCELLED);
    }

    @Override
    protected void onDestroy() {
        if (!finished) {
            finishWith(OXDevicePrompt.RESULT_CANCELLED);
        }
        super.onDestroy();
    }

    private void finishWith(int result) {
        if (finished) {
            return;
        }
        finished = true;
        CancellationSignal signal = cancellation;
        cancellation = null;
        if (signal != null) {
            signal.cancel();
        }
        OXDevicePrompt.Request current = request;
        request = null;
        try {
            if (current != null) {
                OXDevicePrompt.complete(current, result);
            }
        } finally {
            if (!isFinishing()) {
                finish();
            }
        }
    }

    private static String reasonText(int reason) {
        switch (reason) {
            case 0:
                return "Unlock the OX host terminal.";
            case 1:
                return "Change terminal protection in OX Mobile.";
            case 2:
                return "Send the selected keys to the reviewed host.";
            case 3:
                return "Change key transfer protection in OX Mobile.";
            default:
                return null;
        }
    }

    /** API 30+ system BiometricPrompt with strong biometric or device credential. */
    private static final class BiometricApi30 {
        private BiometricApi30() {}

        static void authenticate(OXDevicePromptActivity activity, int reason) {
            KeyguardManager keyguard =
                    (KeyguardManager) activity.getSystemService(Context.KEYGUARD_SERVICE);
            if (keyguard == null || !keyguard.isDeviceSecure()) {
                activity.finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
                return;
            }
            String explanation = reasonText(reason);
            if (explanation == null) {
                activity.finishWith(OXDevicePrompt.RESULT_DENIED);
                return;
            }

            BiometricPrompt prompt;
            try {
                prompt = new BiometricPrompt.Builder(activity)
                        .setTitle(explanation)
                        .setAllowedAuthenticators(
                                BiometricManager.Authenticators.BIOMETRIC_STRONG
                                        | BiometricManager.Authenticators.DEVICE_CREDENTIAL)
                        .build();
            } catch (RuntimeException error) {
                activity.finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
                return;
            }

            CancellationSignal signal = new CancellationSignal();
            activity.cancellation = signal;
            try {
                prompt.authenticate(signal, activity.getMainExecutor(),
                        new BiometricPrompt.AuthenticationCallback() {
                            @Override
                            public void onAuthenticationSucceeded(
                                    BiometricPrompt.AuthenticationResult result) {
                                activity.finishWith(OXDevicePrompt.RESULT_ALLOWED);
                            }

                            @Override
                            public void onAuthenticationError(int code, CharSequence message) {
                                activity.finishWith(errorResult(code));
                            }

                            @Override
                            public void onAuthenticationFailed() {
                                // A rejected biometric may be retried or fall
                                // back to the device credential by the system.
                            }
                        });
            } catch (RuntimeException error) {
                activity.finishWith(OXDevicePrompt.RESULT_UNAVAILABLE);
            }
        }

        private static int errorResult(int code) {
            switch (code) {
                case BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED:
                case BiometricPrompt.BIOMETRIC_ERROR_CANCELED:
                case ERROR_NEGATIVE_BUTTON:
                    return OXDevicePrompt.RESULT_CANCELLED;
                case BiometricPrompt.BIOMETRIC_ERROR_HW_NOT_PRESENT:
                case BiometricPrompt.BIOMETRIC_ERROR_HW_UNAVAILABLE:
                case BiometricPrompt.BIOMETRIC_ERROR_NO_BIOMETRICS:
                case BiometricPrompt.BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL:
                case BiometricPrompt.BIOMETRIC_ERROR_NOT_ENABLED_FOR_APPS:
                case BiometricPrompt.BIOMETRIC_ERROR_SECURITY_UPDATE_REQUIRED:
                    return OXDevicePrompt.RESULT_UNAVAILABLE;
                default:
                    return OXDevicePrompt.RESULT_DENIED;
            }
        }
    }

    /** API 33+ predictive Back reaches the Activity instead of onBackPressed. */
    private static final class BackApi33 {
        private BackApi33() {}

        static void register(OXDevicePromptActivity activity) {
            activity.getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    () -> activity.finishWith(OXDevicePrompt.RESULT_CANCELLED));
        }
    }
}
