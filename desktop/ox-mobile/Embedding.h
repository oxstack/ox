#pragma once
#include <stdbool.h>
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
