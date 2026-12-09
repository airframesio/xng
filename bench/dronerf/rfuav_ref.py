#!/usr/bin/env python3
"""Run RFUAV's own published classifiers on the drone-rf benchmark files.

  rfuav_ref.py DATA --rfuav DIR --weights DIR [--models resnet18,...]
               [--sets test,val] [--noise none,0,10,20] [--out FILE]

A black-box reference run. Nothing from RFUAV is in this repository: --rfuav
is a clone of https://github.com/kitoweeknd/RFUAV (Apache-2.0) and its own
`graphic.RawDataProcessor.generate_images` turns each recording into the
spectrogram images the models were trained on (0.1 s per image, 1024-point
STFT, jet colour map). --weights holds files from the dataset's `weight/exp1`
folder (https://huggingface.co/datasets/BEBO0o/RFUAV/tree/main/weight/exp1).
The published weights know five classes, the DJI drones, so only the DJI
files are scored; a file is right when most of its images are.

The noisy inputs are written by `dronerf_bench noise`, so both tools see the
same samples. Needs torch, torchvision, scipy, matplotlib, pillow, imageio.
"""
import argparse, collections, glob, json, os, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.environ.get("DRONERF_BENCH", os.path.join(HERE, "../../target/release/examples/dronerf_bench"))
CLASSES = ["DJI_AVATA2", "DJI_FPV_COMBO", "DJI_MAVIC3_PRO", "DJI_MINI3", "DJI_MINI4_PRO"]  # training folder order
MODELS = {  # torchvision name: published file, input size from RFUAV's configs
    "resnet18": ("ResNet18.pth", 640), "resnet34": ("ResNet34.pth", 640), "resnet50": ("ResNet50.pth", 640),
    "resnet101": ("ResNet101.pth", 640), "resnet152": ("ResNet152.pth", 640),
    "mobilenet_v3_small": ("mobilenet_v3_small.pth", 640), "mobilenet_v3_large": ("mobilenet_v3_large.pth", 640),
    "vit_b_16": ("vit_b_16.pth", 224), "vit_b_32": ("vit_b_32.pth", 224),
    "swin_v2_t": ("swin_v2_t.pth", 640), "swin_v2_s": ("swin_v2_s.pth", 640), "swin_v2_b": ("swin_v2_b.pth", 640),
}


def load(name, wdir):
    import torch
    from torch import nn
    from torchvision import models
    m = getattr(models, name)(weights=None)
    if name.startswith("resnet"):
        m.fc = nn.Linear(m.fc.in_features, len(CLASSES))
    elif name.startswith("vit"):
        m.heads.head = nn.Linear(m.heads.head.in_features, len(CLASSES))
    elif name.startswith("swin"):
        m.head = nn.Linear(m.head.in_features, len(CLASSES))
    else:
        m.classifier[-1] = nn.Linear(m.classifier[-1].in_features, len(CLASSES))
    # weights_only: tensors only, no code is run from the downloaded file.
    m.load_state_dict(torch.load(os.path.join(wdir, MODELS[name][0]), map_location="cpu", weights_only=True))
    return m.eval()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--rfuav", required=True)
    ap.add_argument("--weights", required=True)
    ap.add_argument("--models", default="resnet18")
    ap.add_argument("--sets", default="test,val")
    ap.add_argument("--noise", default="none,0,10,20")
    ap.add_argument("--out", default=os.path.join(HERE, "results_rfuav_ref.json"))
    args = ap.parse_args()

    sys.path.insert(0, args.rfuav)
    import torch
    from torchvision import transforms
    from graphic.RawDataProcessor import generate_images

    names = args.models.split(",")
    nets = {n: load(n, args.weights) for n in names}
    prep = {n: transforms.Compose([transforms.Resize((MODELS[n][1],) * 2), transforms.ToTensor()]) for n in names}
    out = {"summary": [], "files": []}
    for s in args.sets.split(","):
        files = sorted(glob.glob(os.path.join(args.data, s, "DJI_*.cf32")))
        for noise in args.noise.split(","):
            tally = collections.defaultdict(lambda: [0, 0, 0])  # files right, images right, images
            for f in files:
                tag = os.path.basename(f)[:-5]
                want = CLASSES.index(tag.partition("@")[0])
                secs = min(0.5, os.path.getsize(f) / 8 / 1e8)
                with tempfile.TemporaryDirectory() as td:
                    # Always the same length as run.py scores, noise or not.
                    src = os.path.join(td, "x.iq")
                    if noise != "none":
                        subprocess.run([BENCH, "noise", f, "100000000", f"{secs}", noise, src], check=True)
                    else:
                        with open(f, "rb") as i, open(src, "wb") as o:
                            o.write(i.read(int(secs * 1e8) * 8))
                    images = [im.convert("RGB") for im in generate_images(src)]
                row = {"set": s, "noise_db": noise, "file": tag, "images": len(images), "models": {}}
                for n in names:
                    with torch.no_grad():
                        pred = [int(nets[n](prep[n](im).unsqueeze(0)).argmax(1)) for im in images]
                    votes = collections.Counter(pred).most_common()
                    # No image (excerpt under RFUAV's 0.1 s window): a miss.
                    hit = bool(votes) and votes[0][0] == want and (len(votes) == 1 or votes[0][1] > votes[1][1])
                    t = tally[n]
                    t[0] += hit
                    t[1] += sum(p == want for p in pred)
                    t[2] += len(pred)
                    row["models"][n] = {"correct": bool(hit), "predictions": [CLASSES[p] for p in pred]}
                out["files"].append(row)
                print(s, noise, tag, {n: row["models"][n]["predictions"] for n in names}, flush=True)
            for n in names:
                t = tally[n]
                r = {"set": s, "noise_db": noise, "model": n, "files": len(files), "files_right": t[0],
                     "images": t[2], "images_right": t[1]}
                out["summary"].append(r)
                print(r, flush=True)
    with open(args.out, "w") as f:
        json.dump(out, f, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main()
