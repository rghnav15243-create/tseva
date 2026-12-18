# Downloads the small local AI models used for assisted culling into models/.
# All run on this computer; nothing is sent anywhere. Every file is checked against
# the checksum published by its source.
#
#   face_detection_yunet_2023mar.onnx      230 KB  MIT         OpenCV model zoo   faces + eye/mouth points
#   open_closed_eye.onnx                    46 KB  Apache-2.0  Intel OpenVINO zoo eye open / closed
#   facial_expression_mobilefacenet.onnx   4.8 MB  Apache-2.0  OpenCV model zoo   expression (smile = "happy")
#   object_detection_nanodet_2022nov.onnx  3.8 MB  Apache-2.0  OpenCV model zoo   people, birds, animals (80 kinds)
#   face_mesh_v2.onnx                      5.0 MB  Apache-2.0  Google MediaPipe (ONNX by PINTO model zoo)  478 face points
#   face_blendshapes.onnx                  1.9 MB  Apache-2.0  Google MediaPipe (ONNX by PINTO model zoo)  blink + smile scores
#   person_segmentation_pphumanseg.onnx    6.0 MB  Apache-2.0  OpenCV model zoo   Person mask (PP-HumanSeg)
#   subject_u2netp.onnx                    4.4 MB  Apache-2.0  U-2-Net (ONNX by rembg, MD5 from its code)  Subject mask
#   face_recognition_sface_2021dec.onnx     37 MB  Apache-2.0  OpenCV model zoo   face descriptions (People view)
#   clip_vit_b32_vision.onnx               335 MB  MIT         OpenAI CLIP ViT-B/32 (ONNX by Xenova, HF)  Visual Search, photos
#   clip_vit_b32_text.onnx                 242 MB  MIT         OpenAI CLIP ViT-B/32 (ONNX by Xenova, HF)  Visual Search, text
#   clip_merges.txt                        0.5 MB  MIT         CLIP tokenizer merges (openai/clip-vit-base-patch32)
#   SHA-256 of the SFace and CLIP files are the git-LFS ids published by their repositories.
#   depth_anything_v2_small.onnx            99 MB  Apache-2.0  Depth Anything V2 Small (ONNX by Hugging Face onnx-community)  depth map: Lens Blur, Depth Range mask
#   lama_fp32.onnx                         208 MB  Apache-2.0  LaMa big-lama (Samsung AI; ONNX by Carve on Hugging Face)  Generative Remove
#   detr_resnet50_panoptic.onnx            172 MB  Apache-2.0  DETR ResNet-50 panoptic (Facebook AI; ONNX by Xenova on Hugging Face)  Landscape masks
#   migan_pipeline.onnx                     28 MB  MIT         MI-GAN (Picsart AI Research; ONNX by its author)  smaller, faster Generative Remove; only with -SmallInpaint (used instead of LaMa)
#
# SHA-256 values below are the ones Hugging Face lists for each file (LFS object ids).

param([switch]$SmallInpaint)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $PSScriptRoot '..\models'
New-Item -ItemType Directory -Force $dir | Out-Null
$zoo = 'https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models'
$models = @(
    @{ name = 'face_detection_yunet_2023mar.onnx'; url = "$zoo/face_detection_yunet/face_detection_yunet_2023mar.onnx"; algo = 'SHA256'; hash = '8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4' },
    @{ name = 'object_detection_nanodet_2022nov.onnx'; url = "$zoo/object_detection_nanodet/object_detection_nanodet_2022nov.onnx"; algo = 'SHA256'; hash = '4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186' },
    @{ name = 'facial_expression_mobilefacenet.onnx'; url = "$zoo/facial_expression_recognition/facial_expression_recognition_mobilefacenet_2022july.onnx"; algo = 'SHA256'; hash = '4f61307602fc089ce20488a31d4e4614e3c9753a7d6c41578c854858b183e1a9' },
    @{ name = 'person_segmentation_pphumanseg.onnx'; url = "$zoo/human_segmentation_pphumanseg/human_segmentation_pphumanseg_2023mar.onnx"; algo = 'SHA256'; hash = '552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24' },
    @{ name = 'subject_u2netp.onnx'; url = 'https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2netp.onnx'; algo = 'MD5'; hash = '8e83ca70e441ab06c318d82300c84806' },
    @{ name = 'face_recognition_sface_2021dec.onnx'; url = "$zoo/face_recognition_sface/face_recognition_sface_2021dec.onnx"; algo = 'SHA256'; hash = '0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79' },
    @{ name = 'clip_vit_b32_vision.onnx'; url = 'https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/main/onnx/vision_model.onnx'; algo = 'SHA256'; hash = 'fd6e1402a588279d1723c7534d4bcba5bc0b14b47dfab0e46f8c47b8270d7d40' },
    @{ name = 'clip_vit_b32_text.onnx'; url = 'https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/main/onnx/text_model.onnx'; algo = 'SHA256'; hash = '3f6571f5bad13a97c469c1622e1cfc4d9aef78b79fdbfcff804ca357bfada8cc' },
    @{ name = 'clip_merges.txt'; url = 'https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/main/merges.txt'; algo = 'SHA256'; hash = '9fd691f7c8039210e0fced15865466c65820d09b63988b0174bfe25de299051a' },
    @{ name = 'open_closed_eye.onnx'; url = 'https://storage.openvinotoolkit.org/repositories/open_model_zoo/public/2022.1/open-closed-eye-0001/open_closed_eye.onnx'; algo = 'SHA384'; hash = '2615bce53b55620c629db21b043057600ccc53466f053c0a8277c43577c2db21e48f330cf9b15213016d17cddb8cba27' }
    @{ name = 'depth_anything_v2_small.onnx'; url = 'https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/main/onnx/model.onnx'; algo = 'SHA256'; hash = 'afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c' },
    @{ name = 'detr_resnet50_panoptic.onnx'; url = 'https://huggingface.co/Xenova/detr-resnet-50-panoptic/resolve/main/onnx/model.onnx'; algo = 'SHA256'; hash = 'f41a80cd659d1ae2e4981f2423955d983d28657d747e965ddc980b7768042de1' }
)
if ($SmallInpaint) {
    $models += @{ name = 'migan_pipeline.onnx'; url = 'https://huggingface.co/andraniksargsyan/migan/resolve/main/migan.onnx'; algo = 'SHA256'; hash = '593eba0b7e04730f1b61c0a3cbca68d97d8d6a7ff5c6a44a7b9d7fcd880fc5ae' }
} else {
    $models += @{ name = 'lama_fp32.onnx'; url = 'https://huggingface.co/Carve/LaMa-ONNX/resolve/main/lama_fp32.onnx'; algo = 'SHA256'; hash = '1faef5301d78db7dda502fe59966957ec4b79dd64e16f03ed96913c7a4eb68d6' }
}
foreach ($m in $models) {
    $out = Join-Path $dir $m.name
    if ((Test-Path $out) -and (Get-FileHash $out -Algorithm $m.algo).Hash -eq $m.hash) { Write-Host "ok    $($m.name)"; continue }
    Write-Host "get   $($m.name)"
    Invoke-WebRequest -Uri $m.url -OutFile "$out.part" -UseBasicParsing
    $h = (Get-FileHash "$out.part" -Algorithm $m.algo).Hash
    if ($h -ne $m.hash) { Remove-Item "$out.part"; throw "Checksum mismatch for $($m.name)" }
    Move-Item -Force "$out.part" $out
    Write-Host "ok    $($m.name)  ($([math]::Round((Get-Item $out).Length / 1KB)) KB)"
}

# MediaPipe face mesh + blendshapes come inside archives; only one .onnx is taken from each.
$pinto = 'https://s3.ap-northeast-2.wasabisys.com/pinto-model-zoo'
$archives = @(
    @{ name = 'face_mesh_v2.onnx'; url = "$pinto/410_FaceMeshV2/resources.tar.gz"; member = 'face_landmarks_detector_1x3x256x256.onnx'; hash = '70fe4e14169ca084b03b8103077a4051296e07939a19c1fdfd1f18b3792b4048' },
    @{ name = 'face_blendshapes.onnx'; url = "$pinto/390_BlendShapeV2/resources.tar.gz"; member = 'face_blendshapes.onnx'; hash = '82b330e63efe085bc8351db5391a1708df5b2b4aaa0a7c2653795500d1575b75' }
)
foreach ($m in $archives) {
    $out = Join-Path $dir $m.name
    if ((Test-Path $out) -and (Get-FileHash $out -Algorithm SHA256).Hash -eq $m.hash) { Write-Host "ok    $($m.name)"; continue }
    Write-Host "get   $($m.name)"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("lumen-" + [guid]::NewGuid())
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        Invoke-WebRequest -Uri $m.url -OutFile "$tmp\a.tar.gz" -UseBasicParsing
        tar -xzf "$tmp\a.tar.gz" -C $tmp $m.member
        if ((Get-FileHash "$tmp\$($m.member)" -Algorithm SHA256).Hash -ne $m.hash) { throw "Checksum mismatch for $($m.name)" }
        Move-Item -Force "$tmp\$($m.member)" $out
        Write-Host "ok    $($m.name)"
    } finally { Remove-Item -Recurse -Force $tmp }
}