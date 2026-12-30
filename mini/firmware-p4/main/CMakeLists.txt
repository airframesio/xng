idf_component_register(SRCS "main.c" "board.c" "dongle.c"
                       PRIV_REQUIRES esp_app_format esp_eth esp_netif esp_event nvs_flash usb pthread esp_timer
                                     esp_driver_tsens esp_driver_gpio esp_driver_uart bootloader_support lwip vfs esp_psram)

# The Rust half. The standard library is built along with it, which stable
# Rust only does when told it may (RUSTC_BOOTSTRAP).
set(RUST_DIR ${CMAKE_CURRENT_LIST_DIR}/../rust)
set(RUST_TARGET riscv32imafc-esp-espidf)
set(RUST_OUT ${CMAKE_BINARY_DIR}/rust)
set(RUST_LIB ${RUST_OUT}/${RUST_TARGET}/sdr/libxng_mini_p4.a)
add_custom_target(rust_firmware ALL
    COMMAND ${CMAKE_COMMAND} -E env --unset=CC --unset=CFLAGS
            RUSTC_BOOTSTRAP=1 "RUSTFLAGS=--cfg espidf_time64" CARGO_TARGET_DIR=${RUST_OUT}
            cargo build --profile sdr --locked --target ${RUST_TARGET} -Zbuild-std=std,panic_abort
    WORKING_DIRECTORY ${RUST_DIR}
    BYPRODUCTS ${RUST_LIB}
    USES_TERMINAL
    VERBATIM)
add_library(rust_lib STATIC IMPORTED GLOBAL)
set_property(TARGET rust_lib PROPERTY IMPORTED_LOCATION ${RUST_LIB})
add_dependencies(rust_lib rust_firmware)
add_dependencies(${COMPONENT_LIB} rust_firmware)
target_link_libraries(${COMPONENT_LIB} PRIVATE rust_lib)
# What the standard library calls.
target_link_libraries(rust_lib INTERFACE idf::lwip idf::vfs idf::pthread idf::newlib)

# Faster versions, in crates/xng-mini-sdr/src/fastmath.rs.
target_link_libraries(${COMPONENT_LIB} INTERFACE
    "-Wl,--wrap=sinf" "-Wl,--wrap=cosf" "-Wl,--wrap=atan2f")
