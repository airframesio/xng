// Reference-corpus generator for xng-odid.
//
// Links against opendroneid-core-c (https://github.com/opendroneid/opendroneid-core-c,
// Apache-2.0), the Open Drone ID reference implementation, and prints one JSON
// object per line: the encoded bytes and what the reference decoder makes of
// them. `tests/reference_corpus.rs` decodes the same bytes with xng-odid and
// compares field by field. Nothing from the reference library is compiled
// into xng; this program only calls its public API. See README.md here for
// how to rebuild corpus.jsonl.
//
// Three kinds of case:
//   "enc": plausible values encoded by the reference encoder, then decoded.
//   "raw": 25 random bytes with a valid type nibble, decoded by the reference
//          (every bit pattern, including reserved values and sentinels).
//   "pack": a message pack built by the reference from a full UAS data set.

#include <opendroneid.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static uint64_t rng_state = 0x9E3779B97F4A7C15ull;
static uint32_t rnd(void) {
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    return (uint32_t)(rng_state >> 16);
}
static double uni(double lo, double hi) { return lo + (hi - lo) * (rnd() / 4294967295.0); }

static void hex(const char *key, const uint8_t *b, size_t n) {
    printf("\"%s\":\"", key);
    for (size_t i = 0; i < n; i++) printf("%02x", b[i]);
    printf("\"");
}

static void print_decoded(const uint8_t *m) {
    switch (m[0] >> 4) {
    case ODID_MESSAGETYPE_BASIC_ID: {
        ODID_BasicID_data d; memset(&d, 0, sizeof d);
        int rc = decodeBasicIDMessage(&d, (const ODID_BasicID_encoded *)m);
        printf("\"type\":\"basic_id\",\"ok\":%d,\"id_type\":%d,\"ua_type\":%d,", rc == ODID_SUCCESS, d.IDType, d.UAType);
        hex("uas_id", (const uint8_t *)d.UASID, ODID_ID_SIZE);
        break;
    }
    case ODID_MESSAGETYPE_LOCATION: {
        ODID_Location_data d; memset(&d, 0, sizeof d);
        int rc = decodeLocationMessage(&d, (const ODID_Location_encoded *)m);
        printf("\"type\":\"location\",\"ok\":%d,\"status\":%d,\"direction\":%.9g,\"speed_h\":%.9g,\"speed_v\":%.9g,"
               "\"lat\":%.17g,\"lon\":%.17g,\"alt_baro\":%.9g,\"alt_geo\":%.9g,\"height_type\":%d,\"height\":%.9g,"
               "\"h_acc\":%d,\"v_acc\":%d,\"baro_acc\":%d,\"speed_acc\":%d,\"ts_acc\":%d,\"timestamp\":%.9g",
               rc == ODID_SUCCESS, d.Status, d.Direction, d.SpeedHorizontal, d.SpeedVertical, d.Latitude, d.Longitude,
               d.AltitudeBaro, d.AltitudeGeo, d.HeightType, d.Height, d.HorizAccuracy, d.VertAccuracy, d.BaroAccuracy,
               d.SpeedAccuracy, d.TSAccuracy, d.TimeStamp);
        break;
    }
    case ODID_MESSAGETYPE_AUTH: {
        ODID_Auth_data d; memset(&d, 0, sizeof d);
        int rc = decodeAuthMessage(&d, (const ODID_Auth_encoded *)m);
        printf("\"type\":\"auth\",\"ok\":%d,\"auth_type\":%d,\"page\":%d,\"last_page\":%d,\"length\":%d,\"timestamp\":%u,",
               rc == ODID_SUCCESS, d.AuthType, d.DataPage, d.LastPageIndex, d.Length, d.Timestamp);
        hex("data", d.AuthData, d.DataPage == 0 ? ODID_AUTH_PAGE_ZERO_DATA_SIZE : ODID_AUTH_PAGE_NONZERO_DATA_SIZE);
        break;
    }
    case ODID_MESSAGETYPE_SELF_ID: {
        ODID_SelfID_data d; memset(&d, 0, sizeof d);
        int rc = decodeSelfIDMessage(&d, (const ODID_SelfID_encoded *)m);
        printf("\"type\":\"self_id\",\"ok\":%d,\"desc_type\":%d,", rc == ODID_SUCCESS, d.DescType);
        hex("desc", (const uint8_t *)d.Desc, ODID_STR_SIZE);
        break;
    }
    case ODID_MESSAGETYPE_SYSTEM: {
        ODID_System_data d; memset(&d, 0, sizeof d);
        int rc = decodeSystemMessage(&d, (const ODID_System_encoded *)m);
        printf("\"type\":\"system\",\"ok\":%d,\"operator_location_type\":%d,\"classification_type\":%d,"
               "\"operator_lat\":%.17g,\"operator_lon\":%.17g,\"area_count\":%u,\"area_radius\":%u,"
               "\"area_ceiling\":%.9g,\"area_floor\":%.9g,\"category_eu\":%d,\"class_eu\":%d,"
               "\"operator_alt_geo\":%.9g,\"timestamp\":%u",
               rc == ODID_SUCCESS, d.OperatorLocationType, d.ClassificationType, d.OperatorLatitude, d.OperatorLongitude,
               d.AreaCount, d.AreaRadius, d.AreaCeiling, d.AreaFloor, d.CategoryEU, d.ClassEU, d.OperatorAltitudeGeo,
               d.Timestamp);
        break;
    }
    case ODID_MESSAGETYPE_OPERATOR_ID: {
        ODID_OperatorID_data d; memset(&d, 0, sizeof d);
        int rc = decodeOperatorIDMessage(&d, (const ODID_OperatorID_encoded *)m);
        printf("\"type\":\"operator_id\",\"ok\":%d,\"id_type\":%d,", rc == ODID_SUCCESS, d.OperatorIdType);
        hex("operator_id", (const uint8_t *)d.OperatorId, ODID_ID_SIZE);
        break;
    }
    }
}

static void emit(const char *kind, const uint8_t *m) {
    printf("{\"case\":\"%s\",", kind);
    hex("hex", m, ODID_MESSAGE_SIZE);
    printf(",");
    print_decoded(m);
    printf("}\n");
}

static const char ALNUM[] = "ABCDEFGHJKLMNPQRSTUVWXYZ0123456789";
static void rand_text(char *out, int min, int max) {
    int n = min + (int)(rnd() % (uint32_t)(max - min + 1));
    for (int i = 0; i < n; i++) out[i] = ALNUM[rnd() % (sizeof ALNUM - 1)];
}

static void fill_basic(ODID_BasicID_data *d) {
    memset(d, 0, sizeof *d);
    d->IDType = (ODID_idtype_t)(1 + rnd() % 4);
    d->UAType = (ODID_uatype_t)(rnd() % 16);
    if (d->IDType == ODID_IDTYPE_SERIAL_NUMBER) {
        // ANSI/CTA-2063-A: 4-character manufacturer code, length digit, serial.
        int n = 1 + (int)(rnd() % 15);
        rand_text(d->UASID, 4, 4);
        d->UASID[4] = "0123456789ABCDEF"[n];
        rand_text(d->UASID + 5, n, n);
    } else if (d->IDType == ODID_IDTYPE_CAA_REGISTRATION_ID) {
        rand_text(d->UASID, 1, ODID_ID_SIZE);
    } else {
        for (int i = 0; i < ODID_ID_SIZE; i++) d->UASID[i] = (char)(1 + rnd() % 255);
        if (d->IDType == ODID_IDTYPE_SPECIFIC_SESSION_ID) d->UASID[0] = (char)(1 + rnd() % 2);
    }
}

static void fill_location(ODID_Location_data *d) {
    memset(d, 0, sizeof *d);
    d->Status = (ODID_status_t)(rnd() % 5);
    d->Direction = rnd() % 8 ? (float)uni(0, 360) : INV_DIR;
    d->SpeedHorizontal = rnd() % 8 ? (float)uni(0, rnd() % 4 ? 30 : 254) : INV_SPEED_H;
    d->SpeedVertical = rnd() % 8 ? (float)uni(-62, 62) : INV_SPEED_V;
    d->Latitude = uni(-90, 90);
    d->Longitude = uni(-180, 180);
    d->AltitudeBaro = rnd() % 8 ? (float)uni(-999, 9000) : INV_ALT;
    d->AltitudeGeo = rnd() % 8 ? (float)uni(-999, 31767) : INV_ALT;
    d->HeightType = (ODID_Height_reference_t)(rnd() % 2);
    d->Height = rnd() % 8 ? (float)uni(-100, 500) : INV_ALT;
    d->HorizAccuracy = (ODID_Horizontal_accuracy_t)(rnd() % 13);
    d->VertAccuracy = (ODID_Vertical_accuracy_t)(rnd() % 7);
    d->BaroAccuracy = (ODID_Vertical_accuracy_t)(rnd() % 7);
    d->SpeedAccuracy = (ODID_Speed_accuracy_t)(rnd() % 5);
    d->TSAccuracy = (ODID_Timestamp_accuracy_t)(rnd() % 16);
    d->TimeStamp = rnd() % 8 ? (float)uni(0, 3600) : INV_TIMESTAMP;
}

static void fill_auth(ODID_Auth_data *d, int page, int last) {
    memset(d, 0, sizeof *d);
    d->DataPage = (uint8_t)page;
    d->AuthType = (ODID_authtype_t)(1 + rnd() % 5);
    if (page == 0) {
        d->LastPageIndex = (uint8_t)last;
        int max = ODID_AUTH_PAGE_ZERO_DATA_SIZE + last * ODID_AUTH_PAGE_NONZERO_DATA_SIZE;
        if (max > 255) max = 255;
        d->Length = (uint8_t)(1 + rnd() % (uint32_t)max);
        d->Timestamp = rnd();
    }
    for (int i = 0; i < ODID_AUTH_PAGE_NONZERO_DATA_SIZE; i++) d->AuthData[i] = (uint8_t)rnd();
}

static void fill_selfid(ODID_SelfID_data *d) {
    memset(d, 0, sizeof *d);
    d->DescType = (ODID_desctype_t)(rnd() % 3);
    static const char *TEXTS[] = {"Drone delivery", "Real estate photos", "Survey flight 12", "DronesRUS: Training",
                                  "Pipeline inspection #4", "Recreational", "Search and rescue ops", "x"};
    strncpy(d->Desc, TEXTS[rnd() % 8], ODID_STR_SIZE);
}

static void fill_system(ODID_System_data *d) {
    memset(d, 0, sizeof *d);
    d->OperatorLocationType = (ODID_operator_location_type_t)(rnd() % 3);
    d->ClassificationType = (ODID_classification_type_t)(rnd() % 2);
    d->OperatorLatitude = uni(-90, 90);
    d->OperatorLongitude = uni(-180, 180);
    d->AreaCount = (uint16_t)(1 + rnd() % 300);
    d->AreaRadius = (uint16_t)(rnd() % 2551);
    d->AreaCeiling = rnd() % 4 ? (float)uni(-999, 5000) : INV_ALT;
    d->AreaFloor = rnd() % 4 ? (float)uni(-999, 5000) : INV_ALT;
    d->CategoryEU = (ODID_category_EU_t)(rnd() % 4);
    d->ClassEU = (ODID_class_EU_t)(rnd() % 8);
    d->OperatorAltitudeGeo = rnd() % 4 ? (float)uni(-999, 5000) : INV_ALT;
    d->Timestamp = rnd() % 8 ? rnd() : 0;
}

static void fill_operator(ODID_OperatorID_data *d) {
    memset(d, 0, sizeof *d);
    d->OperatorIdType = ODID_OPERATOR_ID;
    rand_text(d->OperatorId, 1, ODID_ID_SIZE);
}

int main(void) {
    uint8_t m[ODID_MESSAGE_SIZE];
    for (int i = 0; i < 60; i++) {
        ODID_BasicID_data b; fill_basic(&b);
        if (encodeBasicIDMessage((ODID_BasicID_encoded *)m, &b) == ODID_SUCCESS) emit("enc", m);
        ODID_Location_data l; fill_location(&l);
        if (encodeLocationMessage((ODID_Location_encoded *)m, &l) == ODID_SUCCESS) emit("enc", m);
        ODID_Auth_data a; fill_auth(&a, i % 4 == 0 ? 0 : (int)(rnd() % 16), (int)(rnd() % 16));
        if (encodeAuthMessage((ODID_Auth_encoded *)m, &a) == ODID_SUCCESS) emit("enc", m);
        ODID_SelfID_data s; fill_selfid(&s);
        if (encodeSelfIDMessage((ODID_SelfID_encoded *)m, &s) == ODID_SUCCESS) emit("enc", m);
        ODID_System_data y; fill_system(&y);
        if (encodeSystemMessage((ODID_System_encoded *)m, &y) == ODID_SUCCESS) emit("enc", m);
        ODID_OperatorID_data o; fill_operator(&o);
        if (encodeOperatorIDMessage((ODID_OperatorID_encoded *)m, &o) == ODID_SUCCESS) emit("enc", m);
    }
    for (int i = 0; i < 360; i++) {
        for (int k = 0; k < ODID_MESSAGE_SIZE; k++) m[k] = (uint8_t)rnd();
        m[0] = (uint8_t)(((i % 6) << 4) | (rnd() % 3));
        emit("raw", m);
    }
    for (int i = 0; i < 40; i++) {
        ODID_UAS_Data u; memset(&u, 0, sizeof u);
        fill_basic(&u.BasicID[0]); u.BasicIDValid[0] = 1;
        if (rnd() % 2) {
            do fill_basic(&u.BasicID[1]); while (u.BasicID[1].IDType == u.BasicID[0].IDType);
            u.BasicIDValid[1] = 1;
        }
        if (rnd() % 8) { fill_location(&u.Location); u.LocationValid = 1; }
        int pages = (int)(rnd() % 3);
        for (int p = 0; p < pages; p++) {
            fill_auth(&u.Auth[p], p, pages - 1);
            u.Auth[p].AuthType = u.Auth[0].AuthType;
            u.AuthValid[p] = 1;
        }
        if (rnd() % 2) { fill_selfid(&u.SelfID); u.SelfIDValid = 1; }
        if (rnd() % 4) { fill_system(&u.System); u.SystemValid = 1; }
        if (rnd() % 2) { fill_operator(&u.OperatorID); u.OperatorIDValid = 1; }
        uint8_t pack[3 + ODID_PACK_MAX_MESSAGES * ODID_MESSAGE_SIZE];
        int len = odid_message_build_pack(&u, pack, sizeof pack);
        if (len <= 0) continue;
        ODID_UAS_Data back; memset(&back, 0, sizeof back);
        int n = odid_message_process_pack(&back, pack, (size_t)len);
        printf("{\"case\":\"pack\",");
        hex("hex", pack, (size_t)len);
        printf(",\"type\":\"pack\",\"ok\":%d,\"members\":[", n >= 0);
        for (int k = 0; k < pack[2]; k++) {
            if (k) printf(",");
            printf("{");
            print_decoded(pack + 3 + k * ODID_MESSAGE_SIZE);
            printf("}");
        }
        printf("]}\n");
    }
    return 0;
}
