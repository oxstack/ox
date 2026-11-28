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
