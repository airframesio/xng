// What the Rust half calls. Declared again in rust/src/lib.rs.
#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// board.c
void board_id(uint8_t mac[6]);
const char *board_version(void);
void board_restart(void);
float board_temperature(void);
uint32_t board_free_memory(void);
bool board_save(const uint8_t *data, size_t len);
// Bytes stored, or 0. Copies nothing when they are more than `max`.
size_t board_load(uint8_t *data, size_t max);
// Unpredictable, also before any radio or clock runs.
void board_random(uint8_t *out, size_t len);
// Bytes typed on the serial console, or 0. Does not wait.
size_t board_read_console(uint8_t *out, size_t max);
void board_announce(const char *hostname, const char *name);
// Core (-1 for any) and priority of threads this thread starts from now on.
void board_next_thread(int core, int priority, bool fast_stack);

// dongle.c. One caller at a time.
// 0, or why not: see dongle_reason.
int dongle_open(uint32_t wait_ms);
void dongle_close(void);
const char *dongle_reason(int code);
void dongle_ids(uint16_t *vid, uint16_t *pid);
// UTF-8, cut to fit. which: 0 manufacturer, 1 product.
void dongle_string(int which, char *out, size_t max);
// Bytes moved, or below 0.
int dongle_control(bool in, uint16_t value, uint16_t index, uint8_t *data, uint16_t len);
int dongle_start(void);
// Bytes read, 0 after wait_ms without any, or below 0 when it is gone.
int dongle_read(uint8_t *out, size_t max, uint32_t wait_ms);
// Throws away what is waiting.
void dongle_flush(void);
// Bytes dropped since dongle_start because nothing read them.
uint32_t dongle_lost(void);

void board_init(void);
void dongle_init(void);

// Rust.
void firmware_start(void);
