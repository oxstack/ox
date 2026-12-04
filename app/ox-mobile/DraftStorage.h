#pragma once

#include <stdbool.h>

// The app-private Application Support directory for composer drafts. Created
// with data protection and excluded from backup. Returns NULL on failure.
const char *ox_mobile_private_directory(void);

// Apply iOS data protection and backup exclusion to an existing draft file.
bool ox_mobile_protect_private_path(const char *path);
