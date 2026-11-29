#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Rust entry point defined by the probe.
void gpui_ios_register_app(void);

// iOS embedding functions exported by the pinned gpui-mobile revision.
void gpui_ios_set_embedded(void);
void gpui_ios_run_demo(void);
void *gpui_ios_get_window(void);
void *gpui_ios_view_controller(void *window);
void gpui_ios_layout_view(void *window);
bool gpui_ios_request_frame(void *window);
void gpui_ios_did_become_active(void *app);
void gpui_ios_will_resign_active(void *app);

bool ox_terminal_auth_required(void);
void ox_terminal_auth_set_required(bool required);
void ox_device_authenticate(int32_t reason, void *context,
                            void (*reply)(void *context, int32_t result));

// The native iPhone composer exchanges UTF-8 text with the shared draft store.
typedef struct {
    const uint8_t *command;
    size_t command_len;
    const uint8_t *label;
    size_t label_len;
} OXComposerSuggestion;

void ox_ios_show_composer(uint64_t epoch, uint64_t revision, bool visible,
                          bool conversation, bool can_submit, bool running, const uint8_t *text, size_t text_len,
                          const OXComposerSuggestion *suggestions, size_t suggestion_count);
void ox_mobile_composer_event(uint64_t epoch, uint64_t revision, uint32_t action,
                              const uint8_t *text, size_t text_len);

// The phone's light or dark appearance changed while OX Mobile is on screen.
// Rust re-reads it on its own turn, and only acts on the System choice.
void ox_mobile_appearance_changed(void);

// Native QR scanner results. Rust keeps matching values in src/ios_qr.rs.
enum {
    OXQRCodeScanResultCode = 0,
    OXQRCodeScanResultCancelled = 1,
    OXQRCodeScanResultDenied = 2,
    OXQRCodeScanResultUnavailable = 3,
    OXQRCodeScanResultFailed = 4,
};

// Payload bytes are valid only for the call.
typedef void (*OXQRCodeScanCallback)(int result, const uint8_t *payload, size_t len);
bool ox_mobile_is_pairing_qr(const uint8_t *payload, size_t len);

// Presents the scanner from the foreground scene on the main queue. The
// callback receives exactly one result; camera permission is requested first.
void ox_qr_scan_start(OXQRCodeScanCallback callback);
