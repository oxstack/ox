#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Rust entry point: starts GPUI and opens its window. Main thread only.
void ox_ios_run_app(void);

// iOS embedding functions exported by the pinned gpui-mobile revision.
void gpui_ios_set_embedded(void);
void *gpui_ios_get_window(void);
void *gpui_ios_view_controller(void *window);
void gpui_ios_layout_view(void *window);
bool gpui_ios_request_frame(void *window);
void gpui_ios_set_frame_waker(void *window, void (*waker)(void *context), void *context);
void gpui_ios_handle_key_event(void *window, uint32_t key_code, uint32_t modifiers, bool down);
// `text` is an NSString that the call only reads.
void gpui_ios_handle_text_input(void *window, void *text);
bool ox_mobile_terminal_shortcuts_active(void);
bool ox_mobile_terminal_software_keyboard_active(void);
void gpui_ios_did_become_active(void *app);
void gpui_ios_will_resign_active(void *app);

bool ox_terminal_auth_required(void);
void ox_terminal_auth_set_required(bool required);
bool ox_key_transfer_auth_required(void);
void ox_key_transfer_auth_set_required(bool required);
void ox_device_authenticate(int32_t reason, void *context,
                            void (*reply)(void *context, int32_t result));

// The native iPhone composer exchanges UTF-8 text with the shared draft store.
// A row's `insert` is non-empty only for an @ file mention: tapping it sets the
// whole draft to that exact text instead of replacing the draft with `command`.
// A file row also carries the UTF-16 caret it was computed for and the UTF-16
// caret after the inserted tag; the editor applies it only while its own
// selection still matches `caret`.
typedef struct {
    const uint8_t *command;
    size_t command_len;
    const uint8_t *label;
    size_t label_len;
    const uint8_t *insert;
    size_t insert_len;
    bool has_caret;
    size_t caret;
    size_t caret_after;
} OXComposerSuggestion;

void ox_ios_show_composer(uint64_t epoch, uint64_t revision, bool visible,
                          bool conversation, bool terminal, bool can_submit, bool running, bool queue_next, bool editing, bool can_attach_file, bool enter_sends,
                          bool attachments, bool can_attach, bool can_read_transcript,
                          const uint8_t *text, size_t text_len,
                          const OXComposerSuggestion *suggestions, size_t suggestion_count);

typedef struct {
    const uint8_t *text;
    size_t len;
} OXTranscriptRow;

void ox_ios_show_transcript(uint64_t epoch, const OXTranscriptRow *rows, size_t count, bool limited);
// The editor's selection, reported after every text or selection change. The
// bytes are the exact UTF-8 draft it shows and the range is UTF-16, as UIKit
// keeps it. Rust maps a collapsed caret to the byte offset the draft store
// uses and ignores a report that no longer matches the presented draft.
void ox_mobile_composer_selection(uint64_t epoch, uint64_t revision,
                                  const uint8_t *text, size_t text_len,
                                  size_t location, size_t length);
void ox_mobile_composer_event(uint64_t epoch, uint64_t revision, uint32_t action,
                              const uint8_t *text, size_t text_len);

// Hide the native composer's keyboard, keeping its draft. Rust calls it when a
// pan scrolls the GPUI content, as a scroll view with on-drag dismissal would.
void ox_ios_composer_end_editing(void);

// Paste in the native composer when the clipboard holds an image and no text.
// The encoded bytes are valid only for the call; a zero length means UIKit
// could not read the image it offered.
void ox_mobile_composer_paste_image(uint64_t epoch, uint64_t revision,
                                    const uint8_t *bytes, size_t length);

// Give the native composer the keyboard, now or as soon as it is shown.
void ox_ios_composer_begin_editing(void);

// The phone's light or dark appearance changed while OX Mobile is on screen.
// Rust re-reads it on its own turn, and only acts on the System choice.
void ox_mobile_appearance_changed(void);

// Whether iOS Reduce Motion is currently enabled in Accessibility settings.
bool ox_ios_reduce_motion_enabled(void);

// Trigger native iOS haptic feedback (`0=light`, `1=medium`, `2=success`,
// `3=warning`, `4=error`). Safe to call from any thread.
void ox_ios_haptic(uint8_t kind);

// The user completed a left-edge swipe-back gesture in UIKit. Rust handles the
// navigation on its own turn using the same guards as the Back button.
void ox_mobile_edge_back(void);

// Show the keys of a changed keyboard type while a GPUI field keeps focus.
void ox_ios_reload_keyboard(void);

// Open a link with the app the system chose for it. Main thread only.
bool ox_ios_open_url(const uint8_t *url, size_t length);

// Empty the system clipboard. Main thread only.
void ox_ios_clear_clipboard(void);

// Copy exactly this UTF-8 slice to the system clipboard on the main thread.
bool ox_ios_copy_patch(const uint8_t *text, size_t length);

// Presents a settled approval lookup result when the scene is active. The
// UTF-8 bytes are copied before this returns. NULL clears a pending notice.
void ox_ios_set_approval_notice(const uint8_t *text, size_t length);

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
