#include "board.h"

void app_main(void)
{
    board_init();
    dongle_init();
    firmware_start();
}
