/* Feed 802.11 frames to the Open Drone ID reference receiver
 * (opendroneid-core-c, odid_wifi_receive_message_pack_nan_action_frame)
 * and report which it accepts. Built by compare.sh against a fresh
 * checkout of the reference; nothing of the reference lives in xng.
 *
 * stdin:  one frame per line, "<number> <hex of the MPDU, FCS removed>"
 * stdout: "<number>\t<accept 0/1>\t<sender mac>" per frame
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "opendroneid.h"
#include "odid_wifi.h"

int main(void) {
    static char line[8192];
    while (fgets(line, sizeof line, stdin)) {
        int number, used = 0;
        if (sscanf(line, "%d %n", &number, &used) != 1) continue;
        uint8_t buf[2048];
        size_t n = 0;
        for (char *p = line + used; p[0] && p[1] && n < sizeof buf; p += 2) {
            unsigned v;
            if (sscanf(p, "%2x", &v) != 1) break;
            buf[n++] = (uint8_t)v;
        }
        ODID_UAS_Data uas;
        char mac[6] = {0};
        odid_initUasData(&uas);
        int ret = odid_wifi_receive_message_pack_nan_action_frame(&uas, mac, buf, n);
        printf("%d\t%d\t%02x:%02x:%02x:%02x:%02x:%02x\n", number, ret >= 0 ? 1 : 0,
               (uint8_t)mac[0], (uint8_t)mac[1], (uint8_t)mac[2],
               (uint8_t)mac[3], (uint8_t)mac[4], (uint8_t)mac[5]);
    }
    return 0;
}
