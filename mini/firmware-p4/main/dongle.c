// An RTL-SDR on the high-speed USB port: control transfers, and samples from
// bulk endpoint 0x81 into a buffer in PSRAM.
#include "board.h"
#include <stdatomic.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/semphr.h"
#include "freertos/stream_buffer.h"
#include "freertos/task.h"
#include "usb/usb_host.h"

static const char *TAG = "dongle";

#define ENDPOINT 0x81
// 8 transfers of 16 KB: 27 ms at 2.4 MS/s, always one ready for the dongle.
#define TRANSFERS 8
#define TRANSFER_SIZE (16 * 1024)
// Another 0.2 s, for when the decoder is held up.
#define WAITING_SIZE (1024 * 1024)
#define CONTROL_MAX 64

enum { NONE = 1, NOT_OPEN, IN_USE, NO_MEMORY, STILL_CLOSING };

static usb_host_client_handle_t s_client;
static usb_device_handle_t s_dev;
static usb_transfer_t *s_control;
static usb_transfer_t *s_bulk[TRANSFERS];
static SemaphoreHandle_t s_control_done;
static SemaphoreHandle_t s_plugged;
static StreamBufferHandle_t s_waiting;
static atomic_uint s_lost;
static atomic_int s_in_flight;
static atomic_bool s_streaming;
static atomic_bool s_gone;

static void on_client(const usb_host_client_event_msg_t *msg, void *arg)
{
    if (msg->event == USB_HOST_CLIENT_EVENT_NEW_DEV) {
        xSemaphoreGive(s_plugged);
    } else if (msg->event == USB_HOST_CLIENT_EVENT_DEV_GONE && msg->dev_gone.dev_hdl == s_dev) {
        s_gone = true;
    }
}

static void on_control(usb_transfer_t *t)
{
    xSemaphoreGive(s_control_done);
}

static void on_samples(usb_transfer_t *t)
{
    if (t->status == USB_TRANSFER_STATUS_COMPLETED && s_streaming) {
        // All of a transfer or none of it, so I and Q stay in step.
        if (xStreamBufferSpacesAvailable(s_waiting) >= t->actual_num_bytes) {
            xStreamBufferSend(s_waiting, t->data_buffer, t->actual_num_bytes, 0);
        } else {
            s_lost += t->actual_num_bytes;
        }
        if (usb_host_transfer_submit(t) == ESP_OK) {
            return;
        }
    }
    if (s_streaming) {
        // Unplugged, or an error the endpoint has to be cleared of.
        ESP_LOGW(TAG, "samples stopped, status %d", t->status);
        s_gone = true;
    }
    s_in_flight--;
}

static void library_task(void *arg)
{
    for (;;) {
        uint32_t flags;
        usb_host_lib_handle_events(portMAX_DELAY, &flags);
    }
}

static void client_task(void *arg)
{
    for (;;) {
        usb_host_client_handle_events(s_client, portMAX_DELAY);
    }
}

void dongle_init(void)
{
    s_control_done = xSemaphoreCreateBinary();
    s_plugged = xSemaphoreCreateBinary();
    s_waiting = xStreamBufferCreateWithCaps(WAITING_SIZE, 1, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    configASSERT(s_control_done && s_plugged && s_waiting);

    const usb_host_config_t host = {.intr_flags = ESP_INTR_FLAG_LEVEL1};
    ESP_ERROR_CHECK(usb_host_install(&host));
    xTaskCreatePinnedToCore(library_task, "usb", 4096, NULL, 19, NULL, 0);
    const usb_host_client_config_t client = {
        .max_num_event_msg = 5,
        .async = {.client_event_callback = on_client},
    };
    ESP_ERROR_CHECK(usb_host_client_register(&client, &s_client));
    ESP_ERROR_CHECK(usb_host_transfer_alloc(sizeof(usb_setup_packet_t) + CONTROL_MAX, 0, &s_control));
    for (int i = 0; i < TRANSFERS; i++) {
        ESP_ERROR_CHECK(usb_host_transfer_alloc(TRANSFER_SIZE, 0, &s_bulk[i]));
    }
    xTaskCreatePinnedToCore(client_task, "dongle", 4096, NULL, 20, NULL, 0);
}

const char *dongle_reason(int code)
{
    switch (code) {
    case NONE: return "No dongle is plugged in.";
    case NOT_OPEN: return "The USB device could not be opened.";
    case IN_USE: return "The dongle's interface could not be claimed.";
    case NO_MEMORY: return "Out of memory for USB.";
    case STILL_CLOSING: return "Waiting for the last dongle to be let go.";
    default: return "USB failed.";
    }
}

int dongle_open(uint32_t wait_ms)
{
    if (s_dev) {
        dongle_close();
        if (s_dev) {
            return STILL_CLOSING;
        }
    }
    uint8_t addr;
    int n = 0;
    usb_host_device_addr_list_fill(1, &addr, &n);
    if (n == 0) {
        xSemaphoreTake(s_plugged, 0);
        usb_host_device_addr_list_fill(1, &addr, &n);
        if (n == 0) {
            xSemaphoreTake(s_plugged, pdMS_TO_TICKS(wait_ms));
            usb_host_device_addr_list_fill(1, &addr, &n);
        }
    }
    if (n == 0) {
        return NONE;
    }
    s_gone = false;
    if (usb_host_device_open(s_client, addr, &s_dev) != ESP_OK) {
        s_dev = NULL;
        return NOT_OPEN;
    }
    if (usb_host_interface_claim(s_client, s_dev, 0, 0) != ESP_OK) {
        usb_host_device_close(s_client, s_dev);
        s_dev = NULL;
        return IN_USE;
    }
    return 0;
}

void dongle_close(void)
{
    if (!s_dev) {
        return;
    }
    s_streaming = false;
    if (s_in_flight > 0) {
        // Hands every transfer back through on_samples.
        usb_host_endpoint_halt(s_dev, ENDPOINT);
        usb_host_endpoint_flush(s_dev, ENDPOINT);
        for (int i = 0; i < 100 && s_in_flight > 0; i++) {
            vTaskDelay(pdMS_TO_TICKS(10));
        }
    }
    usb_host_endpoint_clear(s_dev, ENDPOINT);
    esp_err_t err = usb_host_interface_release(s_client, s_dev, 0);
    if (err == ESP_OK || err == ESP_ERR_NOT_FOUND) {
        err = usb_host_device_close(s_client, s_dev);
    }
    if (err != ESP_OK) {
        ESP_LOGW(TAG, "not closed: %s", esp_err_to_name(err));
        return;
    }
    s_dev = NULL;
}

void dongle_ids(uint16_t *vid, uint16_t *pid)
{
    const usb_device_desc_t *d = NULL;
    *vid = *pid = 0;
    if (usb_host_get_device_descriptor(s_dev, &d) == ESP_OK) {
        *vid = d->idVendor;
        *pid = d->idProduct;
    }
}

void dongle_string(int which, char *out, size_t max)
{
    size_t n = 0;
    usb_device_info_t info;
    if (usb_host_device_info(s_dev, &info) == ESP_OK) {
        const usb_str_desc_t *s = which ? info.str_desc_product : info.str_desc_manufacturer;
        // Every known dongle's names are plain ASCII.
        for (int i = 0; s && i < (s->bLength - 2) / 2 && n + 1 < max; i++) {
            out[n++] = s->wData[i] < 128 ? s->wData[i] : '?';
        }
    }
    out[n] = 0;
}

int dongle_control(bool in, uint16_t value, uint16_t index, uint8_t *data, uint16_t len)
{
    if (s_gone || !s_dev || len > CONTROL_MAX) {
        return -1;
    }
    usb_setup_packet_t *setup = (usb_setup_packet_t *)s_control->data_buffer;
    setup->bmRequestType = in ? 0xC0 : 0x40;
    setup->bRequest = 0;
    setup->wValue = value;
    setup->wIndex = index;
    setup->wLength = len;
    if (!in) {
        memcpy(s_control->data_buffer + sizeof(*setup), data, len);
    }
    s_control->device_handle = s_dev;
    s_control->bEndpointAddress = 0;
    s_control->callback = on_control;
    s_control->num_bytes = sizeof(*setup) + len;
    if (usb_host_transfer_submit_control(s_client, s_control) != ESP_OK) {
        return -1;
    }
    // The buffer is the library's until this comes, and unplugging brings it
    // too, so there is no giving up early.
    xSemaphoreTake(s_control_done, portMAX_DELAY);
    if (s_control->status != USB_TRANSFER_STATUS_COMPLETED) {
        return -1;
    }
    int n = s_control->actual_num_bytes - (int)sizeof(*setup);
    if (n < 0) {
        return -1;
    }
    if (in) {
        n = n < len ? n : len;
        memcpy(data, s_control->data_buffer + sizeof(*setup), n);
    }
    return n;
}

int dongle_start(void)
{
    s_lost = 0;
    dongle_flush();
    s_streaming = true;
    for (int i = 0; i < TRANSFERS; i++) {
        usb_transfer_t *t = s_bulk[i];
        t->device_handle = s_dev;
        t->bEndpointAddress = ENDPOINT;
        t->callback = on_samples;
        t->num_bytes = TRANSFER_SIZE;
        s_in_flight++;
        if (usb_host_transfer_submit(t) != ESP_OK) {
            s_in_flight--;
            return -1;
        }
    }
    return 0;
}

int dongle_read(uint8_t *out, size_t max, uint32_t wait_ms)
{
    if (s_gone) {
        return -1;
    }
    size_t n = xStreamBufferReceive(s_waiting, out, max, pdMS_TO_TICKS(wait_ms));
    return s_gone ? -1 : (int)n;
}

void dongle_flush(void)
{
    static uint8_t bin[1024];
    // Only what is there now: more keeps coming.
    size_t left = xStreamBufferBytesAvailable(s_waiting);
    while (left > 0) {
        size_t n = xStreamBufferReceive(s_waiting, bin, left < sizeof(bin) ? left : sizeof(bin), 0);
        if (n == 0) {
            break;
        }
        left -= n;
    }
}

uint32_t dongle_lost(void)
{
    return s_lost;
}
