import sys, json, torch, numpy as np
sys.path.insert(0, '/tmp/xfeat')
from modules.xfeat import XFeat
from PIL import Image, ImageOps
img = ImageOps.exif_transpose(Image.open(sys.argv[1]).convert('RGB'))
s = 1600 / max(img.size); img = img.resize((round(img.width * s), round(img.height * s)), Image.BILINEAR)
a = np.asarray(img).astype(np.float32).mean(axis=2)
H, W = (a.shape[0] // 32) * 32, (a.shape[1] // 32) * 32
a = np.asarray(Image.fromarray(a).resize((W, H), Image.BILINEAR), dtype=np.float32)
a.astype('<f4').tofile(sys.argv[2] + '.gray.f32')
xf = XFeat(weights='/tmp/xfeat/weights/xfeat.pt', top_k=4096)
out = xf.detectAndCompute(torch.from_numpy(a)[None, None])[0]
json.dump({'h': H, 'w': W, 'kpts': out['keypoints'][:200].tolist(), 'scores': out['scores'][:200].tolist(),
           'desc': out['descriptors'][:20].tolist(), 'n': len(out['keypoints'])}, open(sys.argv[2] + '.ref.json', 'w'))
print(H, W, len(out['keypoints']), out['keypoints'][:3].tolist(), out['scores'][:3].tolist())
