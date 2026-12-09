// Headless benchmark harness around JAERO's own demodulators + AeroL (MIT).
// Reads mono s16le 48 kHz PCM from a file, prints one line per valid ACARS item.
// A 4th argument "burst" uses JAERO's C-band burst demodulators (1200 bps MSK,
// 10.5 kbps OQPSK) with AeroL in burst mode.
#include <QCoreApplication>
#include <QFile>
#include <QBuffer>
#include <QElapsedTimer>
#include <cstdio>
#include "mskdemodulator.h"
#include "oqpskdemodulator.h"
#include "burstmskdemodulator.h"
#include "burstoqpskdemodulator.h"
#include "aerol.h"

class Sink : public QObject {
    Q_OBJECT
public:
    int n=0;
public slots:
    void acars(ACARSItem &a){
        if(!a.valid) return;
        n++;
        QString msg=a.message; msg.replace('\n',"\\n").replace('\r',"\\r");
        printf("ACARS\t%06X\t%s\t%s\t%d\t%s\n",a.isuitem.AESID,a.PLANEREG.constData(),a.LABEL.constData(),a.moretocome?1:0,msg.toUtf8().constData());
        fflush(stdout);
    }
};

int main(int argc,char**argv){
    QCoreApplication app(argc,argv);
    if(argc<4){fprintf(stderr,"usage: %s file.s16 bitrate freq_center [burst]\n",argv[0]);return 1;}
    QFile f(argv[1]); f.open(QIODevice::ReadOnly); QByteArray pcm=f.readAll();
    double fb=atof(argv[2]); double fc=atof(argv[3]);
    AeroL *aerol=new AeroL(&app);
    QBuffer textout; textout.open(QIODevice::WriteOnly);
    aerol->ConnectSinkDevice(&textout);
    Sink sink;
    QObject::connect(aerol,SIGNAL(ACARSsignal(ACARSItem&)),&sink,SLOT(acars(ACARSItem&)));
    QIODevice *dev;
    bool burst=argc>4&&QString(argv[4])=="burst";
    if(burst&&fb<=1200){
        BurstMskDemodulator *d=new BurstMskDemodulator(&app);
        BurstMskDemodulator::Settings s; s.fb=fb; s.Fs=48000; s.symbolspercycle=16; s.freq_center=fc; s.lockingbw=fb*1.5;
        d->setSettings(s); d->ConnectSinkDevice(aerol);
        QObject::connect(d,SIGNAL(processDemodulatedSoftBits(QVector<short>)),aerol,SLOT(processDemodulatedSoftBits(QVector<short>)));
        QObject::connect(d,SIGNAL(SignalStatus(bool)),aerol,SLOT(SignalStatusSlot(bool)));
        QObject::connect(aerol,SIGNAL(DataCarrierDetect(bool)),d,SLOT(DCDstatSlot(bool)));
        aerol->setSettings(fb,true);
        d->start(); dev=d;
    } else if(burst){
        BurstOqpskDemodulator *d=new BurstOqpskDemodulator(&app);
        BurstOqpskDemodulator::Settings s; s.fb=fb; s.Fs=48000; s.freq_center=fc; s.lockingbw=10500;
        d->setSettings(s); d->ConnectSinkDevice(aerol);
        QObject::connect(d,SIGNAL(processDemodulatedSoftBits(QVector<short>)),aerol,SLOT(processDemodulatedSoftBits(QVector<short>)));
        QObject::connect(d,SIGNAL(SignalStatus(bool)),aerol,SLOT(SignalStatusSlot(bool)));
        aerol->setSettings(fb,true);
        d->start(); dev=d;
    } else if(fb<=1200){
        MskDemodulator *d=new MskDemodulator(&app);
        MskDemodulator::Settings s; s.fb=fb; s.Fs=48000; s.symbolspercycle=12; s.freq_center=fc; s.lockingbw=fb*1.5;
        d->setSettings(s); d->ConnectSinkDevice(aerol);
        QObject::connect(d,SIGNAL(processDemodulatedSoftBits(QVector<short>)),aerol,SLOT(processDemodulatedSoftBits(QVector<short>)));
        QObject::connect(d,SIGNAL(BitRateChanged(double,bool)),aerol,SLOT(setSettings(double,bool)));
        QObject::connect(d,SIGNAL(SignalStatus(bool)),aerol,SLOT(SignalStatusSlot(bool)));
        QObject::connect(aerol,SIGNAL(DataCarrierDetect(bool)),d,SLOT(DCDstatSlot(bool)));
        aerol->setSettings(fb,false);
        d->start(); dev=d;
    } else {
        OqpskDemodulator *d=new OqpskDemodulator(&app);
        OqpskDemodulator::Settings s; s.fb=fb; s.Fs=48000; s.freq_center=fc; s.lockingbw=(fb==8400?8400:10500);
        d->setSettings(s); d->ConnectSinkDevice(aerol);
        QObject::connect(d,SIGNAL(processDemodulatedSoftBits(QVector<short>)),aerol,SLOT(processDemodulatedSoftBits(QVector<short>)));
        QObject::connect(d,SIGNAL(BitRateChanged(double,bool)),aerol,SLOT(setSettings(double,bool)));
        QObject::connect(d,SIGNAL(SignalStatus(bool)),aerol,SLOT(SignalStatusSlot(bool)));
        QObject::connect(aerol,SIGNAL(DataCarrierDetect(bool)),d,SLOT(DCDstatSlot(bool)));
        aerol->setSettings(fb,false);
        d->start(); dev=d;
    }
    QElapsedTimer t; t.start();
    const int chunk=4800*2;
    for(int i=0;i<pcm.size();i+=chunk){
        dev->write(pcm.constData()+i,qMin(chunk,pcm.size()-i));
        app.processEvents();
    }
    app.processEvents();
    fprintf(stderr,"valid_acars=%d elapsed_ms=%lld audio_s=%.1f\n",sink.n,(long long)t.elapsed(),pcm.size()/2/48000.0);
    return 0;
}
#include "main.moc"
