/*
 * A stand-in for SDRplay's API library, for testing xng's native SDRplay
 * backend without a radio. It is compiled against SDRplay's real headers
 * (which xng does not ship: point -I at an installed API's include
 * directory), so the structures the backend fills in are read back here
 * exactly as the real library would read them.
 *
 *   cc -shared -fPIC -I/usr/local/include -o libsdrplay_stub.so sdrplay_stub.c -lpthread -lm
 *   XNG_SDRPLAY_STUB=$PWD/libsdrplay_stub.so cargo test -p xng-sdr --features sdrplay --test sdrplay_stub
 *
 * One radio is "plugged in" (model from STUB_HWVER, default 255 = RSP1A).
 * Init starts a thread that delivers a constant-amplitude tone in packets
 * of 1344 samples. Every Init and Update appends the settings the library
 * sees to the file named by STUB_LOG. Retuning to a magic frequency makes
 * the radio misbehave:
 *   1000001 Hz  an ADC overload event
 *   1000002 Hz  5000 samples go missing from the numbering
 *   1000003 Hz  the radio is unplugged
 */
#include <math.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "sdrplay_api.h"

static sdrplay_api_DevParamsT dev_params;
static sdrplay_api_RxChannelParamsT ch_a, ch_b;
static sdrplay_api_DeviceParamsT params = {&dev_params, &ch_a, &ch_b};
static sdrplay_api_CallbackFnsT fns;
static void *cb_ctx;
static pthread_t thread;
static volatile int running, rf_pending, gap_pending, selected;
static sdrplay_api_TunerSelectT sel_tuner;
static unsigned char hw_ver = SDRPLAY_RSP1A_ID;
static int handle_token;

static sdrplay_api_RxChannelParamsT *chan(void) { return sel_tuner == sdrplay_api_Tuner_B ? &ch_b : &ch_a; }

static void log_state(const char *what, unsigned reason, unsigned ext)
{
    const char *path = getenv("STUB_LOG");
    if (!path) return;
    FILE *f = fopen(path, "a");
    if (!f) return;
    sdrplay_api_RxChannelParamsT *c = chan();
    fprintf(f,
            "%s reason=%08x ext=%08x tuner=%d fs=%.1f ppm=%.3f rf=%.1f bw=%d if=%d dec_en=%d dec=%d wide=%d "
            "agc=%d setpoint=%d grdb=%d lna=%d dc=%d iq=%d dccal=%d track=%d "
            "1a_bias=%d 1a_notch=%d 1a_dab=%d r2_bias=%d r2_amport=%d r2_ant=%d r2_notch=%d "
            "duo_bias=%d duo_amport=%d duo_amnotch=%d duo_notch=%d duo_dab=%d "
            "dx_hdr=%d dx_bias=%d dx_ant=%d dx_notch=%d dx_dab=%d\n",
            what, reason, ext, (int)sel_tuner, dev_params.fsFreq.fsHz, dev_params.ppm, c->tunerParams.rfFreq.rfHz,
            (int)c->tunerParams.bwType, (int)c->tunerParams.ifType, c->ctrlParams.decimation.enable,
            c->ctrlParams.decimation.decimationFactor, c->ctrlParams.decimation.wideBandSignal,
            (int)c->ctrlParams.agc.enable, c->ctrlParams.agc.setPoint_dBfs, c->tunerParams.gain.gRdB,
            c->tunerParams.gain.LNAstate, c->ctrlParams.dcOffset.DCenable, c->ctrlParams.dcOffset.IQenable,
            c->tunerParams.dcOffsetTuner.dcCal, c->tunerParams.dcOffsetTuner.trackTime,
            c->rsp1aTunerParams.biasTEnable, dev_params.rsp1aParams.rfNotchEnable, dev_params.rsp1aParams.rfDabNotchEnable,
            c->rsp2TunerParams.biasTEnable, (int)c->rsp2TunerParams.amPortSel, (int)c->rsp2TunerParams.antennaSel,
            c->rsp2TunerParams.rfNotchEnable, c->rspDuoTunerParams.biasTEnable, (int)c->rspDuoTunerParams.tuner1AmPortSel,
            c->rspDuoTunerParams.tuner1AmNotchEnable, c->rspDuoTunerParams.rfNotchEnable,
            c->rspDuoTunerParams.rfDabNotchEnable, dev_params.rspDxParams.hdrEnable, dev_params.rspDxParams.biasTEnable,
            (int)dev_params.rspDxParams.antennaSel, dev_params.rspDxParams.rfNotchEnable,
            dev_params.rspDxParams.rfDabNotchEnable);
    fclose(f);
}

static void defaults(sdrplay_api_RxChannelParamsT *c)
{
    memset(c, 0, sizeof *c);
    c->tunerParams.bwType = sdrplay_api_BW_0_200;
    c->tunerParams.ifType = sdrplay_api_IF_Zero;
    c->tunerParams.loMode = sdrplay_api_LO_Auto;
    c->tunerParams.gain.gRdB = 50;
    c->tunerParams.gain.minGr = sdrplay_api_NORMAL_MIN_GR;
    c->tunerParams.rfFreq.rfHz = 200000000.0;
    c->tunerParams.dcOffsetTuner.dcCal = 3;
    c->tunerParams.dcOffsetTuner.trackTime = 1;
    c->tunerParams.dcOffsetTuner.refreshRateTime = 2048;
    c->ctrlParams.dcOffset.DCenable = 1;
    c->ctrlParams.dcOffset.IQenable = 1;
    c->ctrlParams.decimation.decimationFactor = 1;
    c->ctrlParams.agc.enable = sdrplay_api_AGC_50HZ;
    c->ctrlParams.agc.setPoint_dBfs = -60;
    c->rsp2TunerParams.antennaSel = sdrplay_api_Rsp2_ANTENNA_A;
}

static void *streamer(void *arg)
{
    (void)arg;
    enum { N = 1344 };
    short xi[N], xq[N];
    unsigned int num = 0;
    double phase = 0.0;
    while (running) {
        for (int i = 0; i < N; i++) {
            xi[i] = (short)(16384.0 * cos(phase));
            xq[i] = (short)(16384.0 * sin(phase));
            phase += 0.05;
        }
        if (gap_pending) {
            num += 5000;
            gap_pending = 0;
        }
        sdrplay_api_StreamCbParamsT p = {num, 0, 0, 0, N};
        if (rf_pending) {
            p.rfChanged = 1;
            rf_pending = 0;
        }
        fns.StreamACbFn(xi, xq, &p, N, 0, cb_ctx);
        num += N;
        usleep(500);
    }
    return NULL;
}

sdrplay_api_ErrT sdrplay_api_Open(void)
{
    const char *hw = getenv("STUB_HWVER");
    if (hw) hw_ver = (unsigned char)atoi(hw);
    return sdrplay_api_Success;
}
sdrplay_api_ErrT sdrplay_api_Close(void) { return sdrplay_api_Success; }
sdrplay_api_ErrT sdrplay_api_ApiVersion(float *v) { *v = SDRPLAY_API_VERSION; return sdrplay_api_Success; }
sdrplay_api_ErrT sdrplay_api_LockDeviceApi(void) { return sdrplay_api_Success; }
sdrplay_api_ErrT sdrplay_api_UnlockDeviceApi(void) { return sdrplay_api_Success; }

sdrplay_api_ErrT sdrplay_api_GetDevices(sdrplay_api_DeviceT *devices, unsigned int *numDevs, unsigned int maxDevs)
{
    *numDevs = 0;
    if (selected || maxDevs == 0) return sdrplay_api_Success;
    memset(&devices[0], 0, sizeof devices[0]);
    strcpy(devices[0].SerNo, "STUB0001");
    devices[0].hwVer = hw_ver;
    devices[0].valid = 1;
    devices[0].tuner = sdrplay_api_Tuner_A;
    if (hw_ver == SDRPLAY_RSPduo_ID) {
        devices[0].tuner = sdrplay_api_Tuner_Both;
        devices[0].rspDuoMode = sdrplay_api_RspDuoMode_Single_Tuner | sdrplay_api_RspDuoMode_Dual_Tuner |
                                sdrplay_api_RspDuoMode_Master;
    }
    *numDevs = 1;
    return sdrplay_api_Success;
}

sdrplay_api_ErrT sdrplay_api_SelectDevice(sdrplay_api_DeviceT *device)
{
    if (selected || strcmp(device->SerNo, "STUB0001") != 0) return sdrplay_api_Fail;
    if (hw_ver == SDRPLAY_RSPduo_ID && device->rspDuoMode != sdrplay_api_RspDuoMode_Single_Tuner)
        return sdrplay_api_InvalidMode;
    selected = 1;
    sel_tuner = device->tuner;
    device->dev = &handle_token;
    memset(&dev_params, 0, sizeof dev_params);
    dev_params.fsFreq.fsHz = 2000000.0;
    defaults(&ch_a);
    defaults(&ch_b);
    return sdrplay_api_Success;
}

sdrplay_api_ErrT sdrplay_api_ReleaseDevice(sdrplay_api_DeviceT *device)
{
    if (!selected || device->dev != &handle_token) return sdrplay_api_Fail;
    selected = 0;
    log_state("release", 0, 0);
    return sdrplay_api_Success;
}

const char *sdrplay_api_GetErrorString(sdrplay_api_ErrT err)
{
    switch (err) {
    case sdrplay_api_Success: return "sdrplay_api_Success";
    case sdrplay_api_Fail: return "sdrplay_api_Fail";
    case sdrplay_api_OutOfRange: return "sdrplay_api_OutOfRange";
    default: return "sdrplay_api_Other";
    }
}

sdrplay_api_ErrorInfoT *sdrplay_api_GetLastError(sdrplay_api_DeviceT *device)
{
    static sdrplay_api_ErrorInfoT info;
    (void)device;
    strcpy(info.message, "stub: setting out of range");
    return &info;
}

sdrplay_api_ErrT sdrplay_api_DebugEnable(HANDLE dev, sdrplay_api_DbgLvl_t lvl)
{
    (void)lvl;
    return dev == &handle_token ? sdrplay_api_Success : sdrplay_api_Fail;
}

sdrplay_api_ErrT sdrplay_api_GetDeviceParams(HANDLE dev, sdrplay_api_DeviceParamsT **deviceParams)
{
    if (dev != &handle_token) return sdrplay_api_Fail;
    *deviceParams = &params;
    return sdrplay_api_Success;
}

sdrplay_api_ErrT sdrplay_api_Init(HANDLE dev, sdrplay_api_CallbackFnsT *callbackFns, void *cbContext)
{
    if (dev != &handle_token || running) return sdrplay_api_Fail;
    /* As the real library: an ADC rate outside 2..10.66 MS/s is refused. */
    if (dev_params.fsFreq.fsHz < 2000000.0 || dev_params.fsFreq.fsHz > 10660000.0) return sdrplay_api_OutOfRange;
    /* The RSP1A has LNA states 0..9. */
    if (hw_ver == SDRPLAY_RSP1A_ID && chan()->tunerParams.gain.LNAstate > 9) return sdrplay_api_OutOfRange;
    log_state("init", 0, 0);
    fns = *callbackFns;
    cb_ctx = cbContext;
    running = 1;
    pthread_create(&thread, NULL, streamer, NULL);
    return sdrplay_api_Success;
}

sdrplay_api_ErrT sdrplay_api_Uninit(HANDLE dev)
{
    if (dev != &handle_token || !running) return sdrplay_api_Fail;
    running = 0;
    pthread_join(thread, NULL);
    log_state("uninit", 0, 0);
    return sdrplay_api_Success;
}

sdrplay_api_ErrT sdrplay_api_Update(HANDLE dev, sdrplay_api_TunerSelectT tuner, sdrplay_api_ReasonForUpdateT reason,
                                    sdrplay_api_ReasonForUpdateExtension1T ext)
{
    if (dev != &handle_token) return sdrplay_api_Fail;
    if (tuner != sel_tuner) return sdrplay_api_InvalidParam;
    log_state("update", (unsigned)reason, (unsigned)ext);
    if (reason & sdrplay_api_Update_Tuner_Frf) {
        long rf = (long)chan()->tunerParams.rfFreq.rfHz;
        sdrplay_api_EventParamsT ev;
        memset(&ev, 0, sizeof ev);
        if (rf == 1000001) {
            ev.powerOverloadParams.powerOverloadChangeType = sdrplay_api_Overload_Detected;
            fns.EventCbFn(sdrplay_api_PowerOverloadChange, sel_tuner, &ev, cb_ctx);
        } else if (rf == 1000002) {
            gap_pending = 1;
        } else if (rf == 1000003) {
            fns.EventCbFn(sdrplay_api_DeviceRemoved, sel_tuner, &ev, cb_ctx);
        }
        rf_pending = 1;
    }
    return sdrplay_api_Success;
}
