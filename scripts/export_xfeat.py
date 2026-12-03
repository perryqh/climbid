import sys, torch, torch.nn.functional as F
sys.path.insert(0, '/tmp/xfeat')
from modules.model import XFeatModel

net = XFeatModel().eval()
net.load_state_dict(torch.load('/tmp/xfeat/weights/xfeat.pt', map_location='cpu'))

x = torch.rand(1, 1, 256, 320) * 255
orig = net._unfold2d(x, 8)
assert torch.equal(orig, F.pixel_unshuffle(x, 8)), "unfold != pixel_unshuffle"

class Export(torch.nn.Module):
    """XFeat backbone + the dense post-processing that's cheap to keep in the graph:
    L2-normalized descriptors, keypoint heatmap at full resolution, reliability map."""
    def __init__(self, net):
        super().__init__()
        self.net = net
        self.net._unfold2d = lambda x, ws=2: F.pixel_unshuffle(x, ws)
    def forward(self, gray):
        feats, kpts, heat = self.net(gray)
        feats = F.normalize(feats, dim=1)
        scores = F.softmax(kpts, 1)[:, :64]
        heatmap = F.pixel_shuffle(scores, 8)  # (B,64,H/8,W/8) -> (B,1,H,W)
        return feats, heatmap, heat

m = Export(net).eval()
# pixel_shuffle must equal XFeat's get_kpts_heatmap reshape
with torch.no_grad():
    f, k, h = net(x)
    s = F.softmax(k, 1)[:, :64]
    B, _, H, W = s.shape
    ref = s.permute(0, 2, 3, 1).reshape(B, H, W, 8, 8).permute(0, 1, 3, 2, 4).reshape(B, 1, H * 8, W * 8)
    assert torch.allclose(ref, F.pixel_shuffle(s, 8)), "heatmap mismatch"

torch.onnx.export(m, (x,), sys.argv[1], input_names=['gray'], output_names=['feats', 'heatmap', 'reliability'],
                  dynamic_axes={'gray': {2: 'h', 3: 'w'}}, opset_version=17, dynamo=False)
print('exported', sys.argv[1])
