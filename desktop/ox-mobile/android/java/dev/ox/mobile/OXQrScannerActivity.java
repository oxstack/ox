package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Canvas;
import android.graphics.ImageFormat;
import android.graphics.Insets;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.graphics.drawable.GradientDrawable;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Size;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.TextView;
import android.window.OnBackInvokedDispatcher;

import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Camera2 QR scanner for the pairing screen.
 *
 * <p>The Activity asks Rust to decode each bounded Y-plane frame through
 * {@link #nativeScanFrame(byte[], int, int)}. Rust applies the shared host
 * invitation validation and returns the invitation text only after it accepts
 * it, so this Activity never logs or forwards arbitrary QR payloads.</p>
 */
public final class OXQrScannerActivity extends Activity
        implements TextureView.SurfaceTextureListener {
    private static final int REQUEST_CAMERA = 9401;
    private static final int MAX_FRAME_SIDE = 1280;
    private static final int MAX_FRAME_PIXELS = 1280 * 960;

    private final AtomicBoolean finished = new AtomicBoolean();
    private final Object cameraLock = new Object();
    private volatile boolean stopped = true;
    private volatile boolean opening;
    private boolean resumed;
    private boolean awaitingPermission;

    private OXQrScanner.Request request;
    private TextureView preview;
    private TextView status;
    private GradientDrawable statusBg;
    private boolean announcedInvalid;
    private volatile HandlerThread cameraThread;
    private volatile Handler cameraHandler;
    private volatile CameraDevice camera;
    private volatile CameraCaptureSession session;
    private volatile ImageReader reader;
    private volatile Surface previewSurface;
    private volatile Size frameSize;
    private volatile byte[] luminance;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        request = OXQrScanner.take();
        if (request == null) {
            // The process was recreated without the Rust request that opened us.
            finish();
            return;
        }
        try {
            // NativeActivity already loaded the library in the normal flow. A
            // restored Activity starts with it unloaded, so load it before the
            // first frame is decoded.
            System.loadLibrary("ox_mobile");
        } catch (Throwable error) {
            finishWith(OXQrScanner.RESULT_FAILED);
            return;
        }
        getWindow().setBackgroundDrawableResource(android.R.color.black);
        buildUi();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    () -> finishWith(OXQrScanner.RESULT_CANCELLED));
        }

        if (!hasCameraPermission()) {
            if (state != null) {
                finishWith(OXQrScanner.RESULT_DENIED);
                return;
            }
            awaitingPermission = true;
            requestPermissions(new String[] { Manifest.permission.CAMERA }, REQUEST_CAMERA);
        }
    }

    private void buildUi() {
        final int hudBg = 0xE012131F;
        final int panelBg = 0xF0222538;
        final int lineStrong = 0xFF494C6C;
        final int fgInk = 0xFFF0EFF8;
        final int accent = 0xFFA6B9FF;

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(android.graphics.Color.BLACK);

        preview = new TextureView(this);
        preview.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        preview.setSurfaceTextureListener(this);
        root.addView(preview, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        // Crisp 4-corner OX Arcade viewfinder reticle matching iOS QRScanner.m.
        View reticle = new ReticleView(this, accent, dp(26), dp(3));
        reticle.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        root.addView(reticle, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        statusBg = new GradientDrawable();
        statusBg.setColor(hudBg);
        statusBg.setCornerRadius(dp(8));
        statusBg.setStroke(dp(1), lineStrong);

        status = new TextView(this);
        status.setText("Point the camera at a pairing QR code from OX Desktop → Settings → Remote access or ox host pair.");
        status.setTextColor(fgInk);
        status.setTextSize(15);
        status.setGravity(Gravity.CENTER);
        status.setPadding(dp(16), dp(12), dp(16), dp(12));
        status.setBackground(statusBg);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        FrameLayout.LayoutParams statusParams = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        statusParams.gravity = Gravity.TOP;
        statusParams.setMargins(dp(16), dp(24), dp(16), 0);
        root.addView(status, statusParams);

        GradientDrawable cancelBg = new GradientDrawable();
        cancelBg.setColor(panelBg);
        cancelBg.setCornerRadius(dp(6));
        cancelBg.setStroke(dp(1), lineStrong);

        Button cancel = new Button(this);
        cancel.setText("Cancel");
        cancel.setAllCaps(false);
        cancel.setTextColor(fgInk);
        cancel.setTextSize(16);
        cancel.setMinHeight(dp(48));
        cancel.setMinimumHeight(dp(48));
        cancel.setPadding(dp(28), dp(10), dp(28), dp(10));
        cancel.setBackground(cancelBg);
        cancel.setOnClickListener(view -> {
            OxHaptics.trigger(this, 0);
            finishWith(OXQrScanner.RESULT_CANCELLED);
        });
        FrameLayout.LayoutParams cancelParams = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cancelParams.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        cancelParams.setMargins(0, 0, 0, dp(32));
        root.addView(cancel, cancelParams);

        // Keep HUD overlays clear of status bar, camera cutout, and navigation bar.
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            int topInset;
            int bottomInset;
            int leftInset;
            int rightInset;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                topInset = bars.top;
                bottomInset = bars.bottom;
                leftInset = bars.left;
                rightInset = bars.right;
            } else {
                topInset = insets.getSystemWindowInsetTop();
                bottomInset = insets.getSystemWindowInsetBottom();
                leftInset = insets.getSystemWindowInsetLeft();
                rightInset = insets.getSystemWindowInsetRight();
            }
            FrameLayout.LayoutParams sp = (FrameLayout.LayoutParams) status.getLayoutParams();
            sp.setMargins(dp(16) + leftInset, dp(16) + topInset, dp(16) + rightInset, 0);
            status.setLayoutParams(sp);

            FrameLayout.LayoutParams cp = (FrameLayout.LayoutParams) cancel.getLayoutParams();
            cp.setMargins(leftInset, 0, rightInset, dp(24) + bottomInset);
            cancel.setLayoutParams(cp);
            return insets;
        });

        setContentView(root);
        root.requestApplyInsets();
    }

    private static final class ReticleView extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final float arm;
        private final float thick;

        ReticleView(Context context, int color, float arm, float thick) {
            super(context);
            this.arm = arm;
            this.thick = thick;
            paint.setColor(color);
            paint.setStyle(Paint.Style.FILL);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            float w = getWidth();
            float h = getHeight();
            if (w <= 0 || h <= 0) return;
            float side = Math.min(Math.min(w, h) * 0.56f, 232f * getResources().getDisplayMetrics().density);
            float left = (w - side) * 0.5f;
            float top = (h - side) * 0.5f;
            float right = left + side;
            float bottom = top + side;
            // Top-left
            canvas.drawRect(left, top, left + arm, top + thick, paint);
            canvas.drawRect(left, top, left + thick, top + arm, paint);
            // Top-right
            canvas.drawRect(right - arm, top, right, top + thick, paint);
            canvas.drawRect(right - thick, top, right, top + arm, paint);
            // Bottom-left
            canvas.drawRect(left, bottom - thick, left + arm, bottom, paint);
            canvas.drawRect(left, bottom - arm, left + thick, bottom, paint);
            // Bottom-right
            canvas.drawRect(right - arm, bottom - thick, right, bottom, paint);
            canvas.drawRect(right - thick, bottom - arm, right, bottom, paint);
        }
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private boolean hasCameraPermission() {
        return checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code != REQUEST_CAMERA) return;
        awaitingPermission = false;
        if (results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED) {
            startCamera();
        } else {
            finishWith(OXQrScanner.RESULT_DENIED);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        if (!awaitingPermission) startCamera();
    }

    @Override
    protected void onPause() {
        resumed = false;
        stopped = true;
        stopCamera();
        // A permission dialog can pause the Activity. Only a scan that already
        // had the camera is cancelled by leaving the app.
        if (!awaitingPermission && !finished.get()) {
            finishWith(OXQrScanner.RESULT_CANCELLED);
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        stopped = true;
        stopCamera();
        if (!finished.getAndSet(true)) {
            OXQrScanner.Request current = request;
            request = null;
            if (current != null) current.complete(OXQrScanner.RESULT_CANCELLED, null);
        }
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        finishWith(OXQrScanner.RESULT_CANCELLED);
    }

    @Override
    public void onConfigurationChanged(Configuration configuration) {
        super.onConfigurationChanged(configuration);
        if (preview != null) configureTransform(preview.getWidth(), preview.getHeight());
    }

    @Override
    public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
        configureTransform(width, height);
        startCamera();
    }

    @Override
    public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {
        configureTransform(width, height);
    }

    @Override
    public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
        stopped = true;
        stopCamera();
        return true;
    }

    @Override
    public void onSurfaceTextureUpdated(SurfaceTexture texture) {}

    private void startCamera() {
        if (finished.get() || opening || camera != null || reader != null) {
            return;
        }
        if (!resumed || awaitingPermission || !hasCameraPermission() || !preview.isAvailable()) {
            return;
        }
        opening = true;
        stopped = false;

        CameraManager manager = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
        try {
            String id = backCamera(manager);
            if (id == null) {
                finishWith(OXQrScanner.RESULT_UNAVAILABLE);
                return;
            }
            CameraCharacteristics characteristics = manager.getCameraCharacteristics(id);
            StreamConfigurationMap map =
                    characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
            frameSize = map == null
                    ? null
                    : chooseFrameSize(map.getOutputSizes(ImageFormat.YUV_420_888));
            if (frameSize == null) {
                finishWith(OXQrScanner.RESULT_UNAVAILABLE);
                return;
            }
            configureTransform(preview.getWidth(), preview.getHeight());
            luminance = new byte[frameSize.getWidth() * frameSize.getHeight()];

            cameraThread = new HandlerThread("ox-qr-camera");
            cameraThread.start();
            Handler handler = new Handler(cameraThread.getLooper());
            cameraHandler = handler;
            reader = ImageReader.newInstance(
                    frameSize.getWidth(), frameSize.getHeight(), ImageFormat.YUV_420_888, 2);
            reader.setOnImageAvailableListener(this::onFrame, handler);

            manager.openCamera(id, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice device) {
                    synchronized (cameraLock) {
                        if (finished.get() || stopped || cameraHandler != handler) {
                            device.close();
                            return;
                        }
                        opening = false;
                        camera = device;
                    }
                    createSession(characteristics, device, handler);
                }

                @Override
                public void onDisconnected(CameraDevice device) {
                    cameraEnded(device, handler, OXQrScanner.RESULT_UNAVAILABLE);
                }

                @Override
                public void onError(CameraDevice device, int error) {
                    cameraEnded(device, handler, OXQrScanner.RESULT_FAILED);
                }
            }, handler);
        } catch (CameraAccessException | SecurityException error) {
            opening = false;
            finishWith(OXQrScanner.RESULT_FAILED);
        }
    }

    private void cameraEnded(CameraDevice device, Handler handler, int result) {
        device.close();
        synchronized (cameraLock) {
            if (cameraHandler != handler || stopped) return;
            opening = false;
            if (camera == device) camera = null;
        }
        finishWith(result);
    }

    private void createSession(CameraCharacteristics characteristics, CameraDevice device,
                               Handler handler) {
        try {
            Surface cameraPreview;
            Surface frameTarget;
            synchronized (cameraLock) {
                if (stopped || cameraHandler != handler || device != camera) return;
                SurfaceTexture texture = preview.getSurfaceTexture();
                if (reader == null || texture == null) {
                    finishWith(OXQrScanner.RESULT_FAILED);
                    return;
                }
                texture.setDefaultBufferSize(frameSize.getWidth(), frameSize.getHeight());
                cameraPreview = new Surface(texture);
                previewSurface = cameraPreview;
                frameTarget = reader.getSurface();
            }
            CaptureRequest.Builder builder =
                    device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            builder.addTarget(cameraPreview);
            builder.addTarget(frameTarget);
            int[] modes = characteristics.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES);
            if (modes != null) {
                for (int mode : modes) {
                    if (mode == CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE) {
                        builder.set(CaptureRequest.CONTROL_AF_MODE,
                                CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                        break;
                    }
                }
            }
            List<Surface> surfaces = Arrays.asList(cameraPreview, frameTarget);
            device.createCaptureSession(surfaces, new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession configured) {
                    synchronized (cameraLock) {
                        if (finished.get() || stopped || cameraHandler != handler) {
                            configured.close();
                            return;
                        }
                        session = configured;
                    }
                    try {
                        configured.setRepeatingRequest(builder.build(), null, handler);
                    } catch (CameraAccessException
                            | IllegalStateException
                            | IllegalArgumentException error) {
                        onConfigureFailed(configured);
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession failed) {
                    failed.close();
                    if (!finished.get() && !stopped && cameraHandler == handler) {
                        finishWith(OXQrScanner.RESULT_FAILED);
                    }
                }
            }, handler);
        } catch (CameraAccessException
                | IllegalStateException
                | IllegalArgumentException error) {
            if (!finished.get() && !stopped && cameraHandler == handler) {
                finishWith(OXQrScanner.RESULT_FAILED);
            }
        }
    }

    private void onFrame(ImageReader source) {
        byte[] frame;
        int width;
        int height;
        // Closing the reader invalidates even a plane buffer already acquired.
        synchronized (cameraLock) {
            if (finished.get() || stopped || source != reader) return;
            frame = luminance;
            Size size = frameSize;
            if (frame == null || size == null) return;
            try (Image image = source.acquireLatestImage()) {
                if (image == null) return;
                width = image.getWidth();
                height = image.getHeight();
                if (width != size.getWidth() || height != size.getHeight()
                        || frame.length < width * height) {
                    return;
                }
                if (!copyLuminance(image.getPlanes()[0], frame, width, height)) return;
            } catch (IllegalStateException | UnsupportedOperationException invalidImage) {
                return;
            }
        }

        // The copied bytes are owned by this reader's callback thread. Teardown
        // can release the camera without waiting for the Rust decoder.
        String result;
        try {
            result = nativeScanFrame(frame, width, height);
        } catch (Throwable error) {
            if (!stopped && source == reader) finishWith(OXQrScanner.RESULT_FAILED);
            return;
        }
        if (result == null || finished.get() || stopped || source != reader) return;
        if (result.isEmpty()) {
            runOnUiThread(() -> {
                if (!finished.get() && !stopped && source == reader && status != null) {
                    status.setText("That code is for something else. Scan the pairing QR from OX Desktop or ox host pair.");
                    if (statusBg != null) {
                        statusBg.setStroke(dp(1), 0xFFF3BC80);
                    }
                    if (!announcedInvalid) {
                        announcedInvalid = true;
                        OxHaptics.trigger(this, 3);
                    }
                }
            });
            return;
        }
        OxHaptics.trigger(this, 2);
        finishWith(OXQrScanner.RESULT_CODE, result);
    }

    private static boolean copyLuminance(Image.Plane plane, byte[] out, int width, int height) {
        ByteBuffer buffer = plane.getBuffer();
        int rowStride = plane.getRowStride();
        int pixelStride = plane.getPixelStride();
        if (rowStride <= 0 || pixelStride <= 0 || rowStride < width) return false;
        int first = buffer.position();
        long last = first + (long) (height - 1) * rowStride
                + (long) (width - 1) * pixelStride;
        if (last >= buffer.limit()) return false;
        if (pixelStride == 1 && rowStride == width) {
            if (buffer.remaining() < width * height) return false;
            buffer.get(out, 0, width * height);
            return true;
        }
        for (int y = 0; y < height; y++) {
            int source = first + y * rowStride;
            int destination = y * width;
            if (pixelStride == 1) {
                buffer.position(source);
                buffer.get(out, destination, width);
            } else {
                for (int x = 0; x < width; x++) {
                    out[destination + x] = buffer.get(source + x * pixelStride);
                }
            }
        }
        return true;
    }

    private void stopCamera() {
        CameraCaptureSession currentSession;
        CameraDevice currentCamera;
        ImageReader currentReader;
        Surface currentSurface;
        HandlerThread thread;
        synchronized (cameraLock) {
            // Let the active frame copy finish before detaching its reader.
            // Queued callbacks then see that their reader is no longer current.
            currentSession = session;
            currentCamera = camera;
            currentReader = reader;
            currentSurface = previewSurface;
            thread = cameraThread;
            session = null;
            camera = null;
            reader = null;
            previewSurface = null;
            cameraThread = null;
            cameraHandler = null;
            opening = false;
        }
        if (currentSession != null) {
            try {
                currentSession.stopRepeating();
            } catch (CameraAccessException | IllegalStateException ignored) {
                // The camera may already have been closed by the system.
            }
            currentSession.close();
        }
        if (currentCamera != null) currentCamera.close();
        if (currentReader != null) {
            currentReader.setOnImageAvailableListener(null, null);
            currentReader.close();
        }
        if (currentSurface != null) currentSurface.release();
        if (thread != null) thread.quitSafely();
    }

    private void finishWith(int result) {
        finishWith(result, null);
    }

    private void finishWith(int result, String payload) {
        if (finished.getAndSet(true)) return;
        runOnUiThread(() -> {
            stopped = true;
            stopCamera();
            OXQrScanner.Request current = request;
            request = null;
            if (current != null) current.complete(result, payload);
            finish();
        });
    }

    private void configureTransform(int viewWidth, int viewHeight) {
        if (preview == null || frameSize == null || viewWidth == 0 || viewHeight == 0) return;
        int rotation = getWindowManager().getDefaultDisplay().getRotation();
        Matrix matrix = new Matrix();
        RectF view = new RectF(0, 0, viewWidth, viewHeight);
        RectF buffer = new RectF(0, 0, frameSize.getHeight(), frameSize.getWidth());
        float centerX = view.centerX();
        float centerY = view.centerY();
        if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
            buffer.offset(centerX - buffer.centerX(), centerY - buffer.centerY());
            matrix.setRectToRect(view, buffer, Matrix.ScaleToFit.FILL);
            float scale = Math.max(
                    (float) viewHeight / frameSize.getHeight(),
                    (float) viewWidth / frameSize.getWidth());
            matrix.postScale(scale, scale, centerX, centerY);
            matrix.postRotate(90 * (rotation - 2), centerX, centerY);
        } else {
            // Center-crop (AspectFill) portrait camera buffer so 16:9 sensor frames
            // never stretch vertically or horizontally on tall phones.
            float bufAspect = (float) frameSize.getHeight() / (float) frameSize.getWidth();
            float viewAspect = (float) viewWidth / (float) viewHeight;
            float scaleX = viewAspect < bufAspect ? bufAspect / viewAspect : 1f;
            float scaleY = viewAspect > bufAspect ? viewAspect / bufAspect : 1f;
            matrix.setScale(scaleX, scaleY, centerX, centerY);
            if (rotation == Surface.ROTATION_180) {
                matrix.postRotate(180, centerX, centerY);
            }
        }
        preview.setTransform(matrix);
    }

    private static String backCamera(CameraManager manager) throws CameraAccessException {
        String[] ids = manager.getCameraIdList();
        for (String id : ids) {
            Integer facing = manager.getCameraCharacteristics(id)
                    .get(CameraCharacteristics.LENS_FACING);
            if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) return id;
        }
        return ids.length == 0 ? null : ids[0];
    }

    private static Size chooseFrameSize(Size[] sizes) {
        if (sizes == null) return null;
        Size best = null;
        long bestScore = Long.MAX_VALUE;
        for (Size size : sizes) {
            long pixels = (long) size.getWidth() * size.getHeight();
            if (size.getWidth() > MAX_FRAME_SIDE || size.getHeight() > MAX_FRAME_SIDE) continue;
            if (pixels > MAX_FRAME_PIXELS) continue;
            long score = Math.abs(pixels - 1280L * 720L);
            if (score < bestScore) {
                bestScore = score;
                best = size;
            }
        }
        return best;
    }

    /** Returns null for no QR, "" for a non-pairing QR, or the invitation text. */
    private static native String nativeScanFrame(byte[] luminance, int width, int height);
}
