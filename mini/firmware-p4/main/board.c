// Settings, Ethernet, the clock and the name on the network.
#include "board.h"
#include <stdio.h>
#include <string.h>
#include "bootloader_random.h"
#include "driver/temperature_sensor.h"
#include "driver/uart.h"
#include "esp_app_desc.h"
#include "esp_eth.h"
#include "esp_event.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_mac.h"
#include "esp_netif.h"
#include "esp_netif_sntp.h"
#include "esp_pthread.h"
#include "esp_random.h"
#include "esp_system.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "mdns.h"
#include "nvs_flash.h"

static const char *TAG = "board";
static temperature_sensor_handle_t s_temperature;
static nvs_handle_t s_nvs;
static esp_netif_t *s_netif;

void board_id(uint8_t mac[6])
{
    ESP_ERROR_CHECK(esp_read_mac(mac, ESP_MAC_ETH));
}

const char *board_version(void)
{
    return esp_app_get_description()->version;
}

void board_restart(void)
{
    esp_restart();
}

float board_temperature(void)
{
    float c = 0;
    if (!s_temperature || temperature_sensor_get_celsius(s_temperature, &c) != ESP_OK) {
        return -273;
    }
    return c;
}

uint32_t board_free_memory(void)
{
    return heap_caps_get_free_size(MALLOC_CAP_8BIT);
}

bool board_save(const uint8_t *data, size_t len)
{
    return nvs_set_blob(s_nvs, "config", data, len) == ESP_OK && nvs_commit(s_nvs) == ESP_OK;
}

size_t board_load(uint8_t *data, size_t max)
{
    size_t len = 0;
    if (nvs_get_blob(s_nvs, "config", NULL, &len) != ESP_OK) {
        return 0;
    }
    if (len <= max && nvs_get_blob(s_nvs, "config", data, &len) != ESP_OK) {
        return 0;
    }
    return len;
}

void board_random(uint8_t *out, size_t len)
{
    // The chip has no radio to draw noise from, so its analogue noise source
    // is switched on for this.
    static SemaphoreHandle_t lock;
    static StaticSemaphore_t storage;
    static portMUX_TYPE first = portMUX_INITIALIZER_UNLOCKED;
    taskENTER_CRITICAL(&first);
    if (!lock) {
        lock = xSemaphoreCreateMutexStatic(&storage);
    }
    taskEXIT_CRITICAL(&first);
    xSemaphoreTake(lock, portMAX_DELAY);
    bootloader_random_enable();
    esp_fill_random(out, len);
    bootloader_random_disable();
    xSemaphoreGive(lock);
}

size_t board_read_console(uint8_t *out, size_t max)
{
    int n = uart_read_bytes(CONFIG_ESP_CONSOLE_UART_NUM, out, max, 0);
    return n > 0 ? n : 0;
}

void board_announce(const char *hostname, const char *name)
{
    esp_netif_set_hostname(s_netif, hostname);
    mdns_hostname_set(hostname);
    mdns_instance_name_set(name);
    if (!mdns_service_exists("_http", "_tcp", NULL)) {
        uint8_t mac[6];
        char id[13];
        board_id(mac);
        snprintf(id, sizeof id, "%02x%02x%02x%02x%02x%02x", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
        mdns_txt_item_t txt[] = {{"product", "Airframes Decoder"}, {"id", id}, {"board", "ESP32-P4"}};
        ESP_ERROR_CHECK_WITHOUT_ABORT(mdns_service_add(NULL, "_http", "_tcp", 80, txt, 3));
    }
}

void board_next_thread(int core, int priority, bool fast_stack)
{
    esp_pthread_cfg_t cfg = esp_pthread_get_default_config();
    cfg.pin_to_core = core < 0 ? tskNO_AFFINITY : core;
    cfg.prio = priority;
    cfg.stack_alloc_caps = MALLOC_CAP_8BIT | (fast_stack ? MALLOC_CAP_INTERNAL : MALLOC_CAP_SPIRAM);
    cfg.inherit_cfg = true;
    ESP_ERROR_CHECK_WITHOUT_ABORT(esp_pthread_set_cfg(&cfg));
}

static void on_ip(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    ESP_LOGI(TAG, "address " IPSTR, IP2STR(&((ip_event_got_ip_t *)data)->ip_info.ip));
}

static void start_ethernet(void)
{
    ESP_ERROR_CHECK(esp_netif_init());
    esp_netif_config_t netif_cfg = ESP_NETIF_DEFAULT_ETH();
    s_netif = esp_netif_new(&netif_cfg);

    eth_mac_config_t mac_cfg = ETH_MAC_DEFAULT_CONFIG();
    eth_esp32_emac_config_t emac_cfg = ETH_ESP32_EMAC_DEFAULT_CONFIG();
    emac_cfg.smi_gpio.mdc_num = CONFIG_BOARD_ETH_MDC_GPIO;
    emac_cfg.smi_gpio.mdio_num = CONFIG_BOARD_ETH_MDIO_GPIO;
    eth_phy_config_t phy_cfg = ETH_PHY_DEFAULT_CONFIG();
    phy_cfg.phy_addr = CONFIG_BOARD_ETH_PHY_ADDR;
    phy_cfg.reset_gpio_num = CONFIG_BOARD_ETH_PHY_RESET_GPIO;
    esp_eth_config_t cfg = ETH_DEFAULT_CONFIG(esp_eth_mac_new_esp32(&emac_cfg, &mac_cfg),
                                              esp_eth_phy_new_generic(&phy_cfg));
    esp_eth_handle_t eth = NULL;
    // A board without the PHY still runs, and says why it can't be reached.
    esp_err_t err = esp_eth_driver_install(&cfg, &eth);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "no Ethernet: %s. Check the pins in menuconfig.", esp_err_to_name(err));
        return;
    }
    ESP_ERROR_CHECK(esp_netif_attach(s_netif, esp_eth_new_netif_glue(eth)));
    ESP_ERROR_CHECK(esp_event_handler_register(IP_EVENT, IP_EVENT_ETH_GOT_IP, on_ip, NULL));
    ESP_ERROR_CHECK(esp_eth_start(eth));
}

void board_init(void)
{
    esp_err_t err = nvs_flash_init();
    if (err == ESP_ERR_NVS_NO_FREE_PAGES || err == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        ESP_ERROR_CHECK(nvs_flash_erase());
        err = nvs_flash_init();
    }
    ESP_ERROR_CHECK(err);
    ESP_ERROR_CHECK(uart_driver_install(CONFIG_ESP_CONSOLE_UART_NUM, 4096, 0, 0, NULL, 0));
    ESP_ERROR_CHECK(nvs_open("airframes", NVS_READWRITE, &s_nvs));

    temperature_sensor_config_t t = TEMPERATURE_SENSOR_CONFIG_DEFAULT(10, 80);
    if (temperature_sensor_install(&t, &s_temperature) == ESP_OK) {
        temperature_sensor_enable(s_temperature);
    }

    ESP_ERROR_CHECK(esp_event_loop_create_default());
    start_ethernet();
    ESP_ERROR_CHECK(mdns_init());
    esp_sntp_config_t sntp = ESP_NETIF_SNTP_DEFAULT_CONFIG("pool.ntp.org");
    ESP_ERROR_CHECK(esp_netif_sntp_init(&sntp));
}
