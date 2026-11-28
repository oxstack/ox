package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Size;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.TextView;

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
    private volatile boolean stopped = true;
    private volatile boolean opening;
    private boolean resumed;
    private boolean awaitingPermission;
    private boolean decoding;

    private OXQrScanner.Request request;
    private TextureView preview;
    private TextView status;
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
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(android.graphics.Color.BLACK);

        preview = new TextureView(this);
        preview.setSurfaceTextureListener(this);
        root.addView(preview, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        status = new TextView(this);
        status.setText("Point the camera at a pairing QR code from OX Desktop → Settings → Remote access or ox host pair.");
        status.setTextColor(android.graphics.Color.WHITE);
        status.setTextSize(16);
        status.setGravity(Gravity.CENTER);
        status.setPadding(dp(16), dp(12), dp(16), dp(12));
        status.setBackgroundColor(0xA6000000);
        FrameLayout.LayoutParams statusParams = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        statusParams.gravity = Gravity.TOP;
        statusParams.setMargins(dp(16), dp(24), dp(16), 0);
        root.addView(status, statusParams);

        Button cancel = new Button(this);
        cancel.setText("Cancel");
        cancel.setOnClickListener(view -> finishWith(OXQrScanner.RESULT_CANCELLED));
        FrameLayout.LayoutParams cancelParams = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cancelParams.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        cancelParams.setMargins(0, 0, 0, dp(32));
        root.addView(cancel, cancelParams);

        setContentView(root);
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
            cameraHandler = new Handler(cameraThread.getLooper());
            reader = ImageReader.newInstance(
                    frameSize.getWidth(), frameSize.getHeight(), ImageFormat.YUV_420_888, 2);
            reader.setOnImageAvailableListener(this::onFrame, cameraHandler);

            manager.openCamera(id, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice device) {
                    opening = false;
                    if (finished.get() || stopped) {
                        device.close();
                        return;
                    }
                    camera = device;
                    createSession(characteristics);
                }

                @Override
                public void onDisconnected(CameraDevice device) {
                    opening = false;
                    device.close();
                    if (camera == device) camera = null;
                    finishWith(OXQrScanner.RESULT_UNAVAILABLE);
                }

                @Override
                public void onError(CameraDevice device, int error) {
                    opening = false;
                    device.close();
                    if (camera == device) camera = null;
                    finishWith(OXQrScanner.RESULT_FAILED);
                }
            }, cameraHandler);
        } catch (CameraAccessException | SecurityException error) {
            opening = false;
            finishWith(OXQrScanner.RESULT_FAILED);
        }
    }

    private void createSession(CameraCharacteristics characteristics) {
        CameraDevice device = camera;
        ImageReader currentReader = reader;
        SurfaceTexture texture = preview.getSurfaceTexture();
        if (device == null || currentReader == null || texture == null) {
            if (!finished.get() && !stopped) finishWith(OXQrScanner.RESULT_FAILED);
            return;
        }
        try {
            texture.setDefaultBufferSize(frameSize.getWidth(), frameSize.getHeight());
            previewSurface = new Surface(texture);
            List<Surface> surfaces = Arrays.asList(previewSurface, currentReader.getSurface());
            CaptureRequest.Builder builder =
                    device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            builder.addTarget(previewSurface);
            builder.addTarget(currentReader.getSurface());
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
            device.createCaptureSession(surfaces, new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession configured) {
                    if (finished.get() || stopped) {
                        configured.close();
                        return;
                    }
                    session = configured;
                    try {
                        configured.setRepeatingRequest(builder.build(), null, cameraHandler);
                    } catch (CameraAccessException
                            | IllegalStateException
                            | IllegalArgumentException error) {
                        configured.close();
                        if (!finished.get() && !stopped) {
                            finishWith(OXQrScanner.RESULT_FAILED);
                        }
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession failed) {
                    failed.close();
                    if (!finished.get() && !stopped) {
                        finishWith(OXQrScanner.RESULT_FAILED);
                    }
                }
            }, cameraHandler);
        } catch (CameraAccessException
                | IllegalStateException
                | IllegalArgumentException error) {
            if (!finished.get() && !stopped) finishWith(OXQrScanner.RESULT_FAILED);
        }
    }

    private void onFrame(ImageReader source) {
        // A queued frame can arrive after the UI thread closed the reader.
        if (finished.get() || stopped) return;
        Image image;
        try {
            image = source.acquireLatestImage();
        } catch (IllegalStateException closed) {
            return;
        }
        if (image == null) return;
        byte[] frame = luminance;
        Size size = frameSize;
        int width;
        int height;
        try {
            if (finished.get() || stopped || decoding || frame == null || size == null) return;
            width = image.getWidth();
            height = image.getHeight();
            if (width != size.getWidth() || height != size.getHeight()
                    || frame.length < width * height) {
                return;
            }
            if (!copyLuminance(image.getPlanes()[0], frame, width, height)) return;
        } catch (IllegalStateException closed) {
            // stopCamera invalidated the image while this frame was copied.
            return;
        } finally {
            try {
                image.close();
            } catch (IllegalStateException ignored) {
                // The reader was closed while this frame was outstanding.
            }
        }

        decoding = true;
        try {
            String result;
            try {
                result = nativeScanFrame(frame, width, height);
            } catch (Throwable error) {
                finishWith(OXQrScanner.RESULT_FAILED);
                return;
            }
            if (result == null || finished.get() || stopped) return;
            if (result.isEmpty()) {
                runOnUiThread(() -> {
                    if (!finished.get() && status != null) {
                        status.setText("That code is for something else. Scan the pairing QR from OX Desktop or ox host pair.");
                    }
                });
                return;
            }
            finishWith(OXQrScanner.RESULT_CODE, result);
        } finally {
            decoding = false;
        }
    }

    private static boolean copyLuminance(Image.Plane plane, byte[] out, int width, int height) {
        ByteBuffer buffer = plane.getBuffer();
        int rowStride = plane.getRowStride();
        int pixelStride = plane.getPixelStride();
        if (rowStride <= 0 || pixelStride <= 0 || rowStride < width) return false;
        long last = (long) (height - 1) * rowStride + (long) (width - 1) * pixelStride;
        if (last >= buffer.limit()) return false;
        if (pixelStride == 1 && rowStride == width) {
            if (buffer.remaining() < width * height) return false;
            buffer.get(out, 0, width * height);
            return true;
        }
        for (int y = 0; y < height; y++) {
            int source = y * rowStride;
            int destination = y * width;
            for (int x = 0; x < width; x++) {
                out[destination + x] = buffer.get(source + x * pixelStride);
            }
        }
        return true;
    }

    private void stopCamera() {
        CameraCaptureSession currentSession = session;
        session = null;
        if (currentSession != null) {
            try {
                currentSession.stopRepeating();
            } catch (CameraAccessException | IllegalStateException ignored) {
                // The camera may already have been closed by the system.
            }
            currentSession.close();
        }
        CameraDevice currentCamera = camera;
        camera = null;
        if (currentCamera != null) currentCamera.close();
        ImageReader currentReader = reader;
        reader = null;
        if (currentReader != null) {
            try {
                currentReader.setOnImageAvailableListener(null, null);
            } catch (IllegalStateException ignored) {
                // The reader was already closed.
            }
            currentReader.close();
        }
        Surface currentSurface = previewSurface;
        previewSurface = null;
        if (currentSurface != null) currentSurface.release();
        HandlerThread thread = cameraThread;
        cameraThread = null;
        cameraHandler = null;
        if (thread != null) thread.quitSafely();
        opening = false;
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
        } else if (rotation == Surface.ROTATION_180) {
            matrix.postRotate(180, centerX, centerY);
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
