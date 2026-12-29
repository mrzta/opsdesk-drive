# Photo search on your own devices: the plan

Written on 28 December 2026. Our side comes from reading the code in this folder, including work that is not committed yet. The rest comes from the linked pages. Nothing was built and no model was downloaded.

How sure each number is:

- **Published**: somebody else measured it. The link is next to it.
- **Measured here**: measured on this laptop (Intel Core Ultra 7 165H) with made-up data.
- **Estimate**: worked out, not measured. It can be wrong by a factor of two or more.

## In short

**What you get.** You type "dog on a beach" in the phone app or the Windows app and see the photos that match, best first. It works in many languages. The server never sees the photos, the words you type or the answers.

**How it works.** A small recognition model looks at each photo once and turns it into a list of 768 numbers that describe what is in it. Your words are turned into the same kind of list. The app then finds the photos whose numbers are closest. All of this happens on your phone or PC. The lists are sealed with your vault keys and kept in the drive, so one device does the work and the others can use it.

**What I recommend**

| Question | Answer |
| --- | --- |
| Model | **SigLIP 2, size B/16 at 224 pixels**, made by Google. Free to use in apps (Apache 2.0). It has already been run on a Galaxy S26 |
| Phone | Google's **LiteRT**. Graphics chip first, normal processor as the fallback, AI chip as a later step |
| Windows | **Windows ML**. It is already inside our app, so it adds nothing. AI chip first, normal processor as the fallback |
| Where the model comes from | **Your own server**, when you switch photo search on. The app checks it against a fingerprint. No new company is involved |
| Storage | Small sealed packs, about 0.8 KB per photo. 10,000 photos take 8 MB, 100,000 take 84 MB |
| When it runs | New photos right after backup. Old photos only while charging and not in use |

**How long 10,000 photos take (estimates):** about 10 to 15 minutes on an S26 or a recent PC, and 1 to 4 hours on an old phone. That is when the photos are already on that device. If they have to come from the server first, the download takes longer than the recognition: 40 GB is about an hour at 100 Mbit/s.

**About the AI chip.** It helps, but less than you might expect. On a Snapdragon S26 the graphics chip needs 13.7 thousandths of a second per photo and the AI chip 6.9 ([published](https://huggingface.co/litert-community/SigLIP2-base-patch16-224)). Over 10,000 photos that saves about one minute. Opening the photo files takes longer than either. The real gain should be battery and heat, and I found no figures for that. So the plan starts with what works on every phone and adds the AI chip after that.

**What I need from you**

1. **An OK for the downloads** in [the list below](#downloads-that-need-your-ok). Step 1 needs about 2.5 GB of models on this laptop, plus the tools to convert them.
2. **Which S26 do you have?** The S26 and S26+ use Samsung's Exynos 2600 chip everywhere except North America, China and Japan, which get a Snapdragon ([GSMArena](https://m.gsmarena.com/galaxy_s26_debuts_with_larger_63_screen_and_4300mah_battery_s26_also_launches-news-71699.php)). The published S26 speeds are for the Snapdragon. For the Exynos I found none.
3. **All languages, or English only?** I recommend all. It makes the download bigger: about 380 to 480 MB per device, once. I expect to bring that under 300 MB, but that has to be tested.

**Biggest risk.** To fit on phones the model is rounded to smaller numbers, and each kind of chip rounds a little differently. I found no published test of how much this harms the answers of this model, and [a guide by AMD](https://vitisai.docs.amd.com/projects/gen2/en/latest/docs/model_compilation/mixed_precision_compilation.html) says that models of this kind "typically lose accuracy" when everything is rounded to 8 bits. Step 1 measures it before anything is built.

## Where it stands

Added later on 28 December 2026. Measured on this laptop with 34 pictures that come with Windows, crops of them, and 30 searches in 9 languages. **These are not real photos, so how often the right photo is found is still to be tested.**

| Question | Answer |
| --- | --- |
| Does the 8-bit version answer like the full one? | Yes. Our own version agrees to 0.997 or better on the AI chip, and to 0.993 or better with the engine in our Windows app. The limit was 0.98 |
| The ready-made 8-bit version from the internet? | No. It agrees to 0.66 at worst, and half of the first ten results differ. We made our own |
| A word table with 4 bits? | No. A quarter of the first ten results change. So it stays at 8 bits, and a device needs 388 MB |
| Time for one photo | 20 ms on the AI chip and 13 ms on the built-in graphics chip, both with Intel's test kit. About 230 to 285 ms on part of the normal processor, with the engine in our app. That is about 45 minutes for 10,000 photos |
| Time for one search | About 60 ms for the words, and 14 ms for comparing 100,000 photos |

**Built and tested:** steps 2 to 7 and step 9, on Windows and on the Android emulator. What the phone found was used on the PC without looking at a photo again, with the same results. `install.sh` puts the model files onto the server; that part was tested with a pretend server only. A whole run with a server, the real model and the Windows parts found the right pictures.

**Changed from the plan below**

- **Packs count only with the current keys,** not with replaced ones. Otherwise someone with a lost device and control of the server could add results. A device that has its own copies seals them again.
- **Android uses the same engine as Windows** (ONNX Runtime 1.32.0) and not LiteRT. Both use the same files and give the same answers, and nothing has to be converted twice. The app grows from 21 to about 40 MB.
- **The engine's usage reporting is off.** The Android version would report to Microsoft by itself. The part that connects is taken out, and the build fails if it comes back.
- **Photos are read from the phone's gallery** when they are still there, and only otherwise from the server. The small previews are not good enough: a fifth of the first ten results would change.
- **Words are split by our own code,** so no Rust library is needed. It gives the same as the original for 2,205 texts.
- **DirectML,** the way to graphics chips that the engine already has, refused our files. Left for later.

**Still open:** the test with real photos and the limit for "nothing found" (0.08 for now), speed, battery and warmth on a real phone, videos on Windows (a phone does them), and the AI chip on Windows. The model files have to be published as the GitHub release `photo-model-1` before the first release with photo search.

---

# The technical part

## 1. The model

### Recommendation

Use [google/siglip2-base-patch16-224](https://huggingface.co/google/siglip2-base-patch16-224). Compare it once with EmbeddingGemma 2 on the same photos in step 1, and switch only if the rule below says so.

Why this one:

- **The licence allows it.** The model page is tagged `apache-2.0`, and Google's repository says that everything in it "(including models and colabs)" is under [Apache 2.0](https://github.com/google-research/big_vision#license) unless noted otherwise. We must ship the licence text, keep notices and say that we converted the files. Put this on the About page of both apps and next to the files on the server.
- **It has run on the target phone**, on both the graphics chip and the AI chip.
- **It speaks many languages.** Training data covered [109 languages](https://arxiv.org/html/2502.14786v1), about 90% of it from English pages.
- **It fits all makers' chips on paper.** See the table of chips in part 2.

### Candidates

ImageNet: how often it names the subject of a photo correctly, out of 1,000 choices. COCO: how often the right photo comes first for a written description. Higher is better in both. "8-bit size" is the whole model, for pictures and for words.

| Model | Licence of the weights | 8-bit size | ImageNet | COCO | Languages | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| **SigLIP 2 B/16, 224 px** | [Apache 2.0](https://huggingface.co/google/siglip2-base-patch16-224) | [378 MB](https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX) | [78.2](https://arxiv.org/html/2502.14786v1) | [52.1](https://arxiv.org/html/2502.14786v1) | Many | **Use this** |
| SigLIP 2 B/32, 256 px | [Apache 2.0](https://huggingface.co/google/siglip2-base-patch32-256) | [379 MB](https://huggingface.co/onnx-community/siglip2-base-patch32-256-ONNX) | [74.0](https://arxiv.org/html/2502.14786v1) | [47.2](https://arxiv.org/html/2502.14786v1) | Many | Fallback if old phones are too slow. It cuts a photo into 64 pieces instead of 196, so about a third of the work |
| EmbeddingGemma 2, words and pictures | [Apache 2.0](https://gemma.ai/models/embeddinggemma/model-card-v2/), and the card adds a list of forbidden uses | [388 MB](https://huggingface.co/litert-community/embeddinggemma-2-text-vision-440m-litert-lm) (mostly 4-bit) | Not given | Not given | 100+ | Newest (October 2026). Test it in step 1. Much slower, see below |
| Perception Encoder S/16, 384 px | [Apache 2.0](https://github.com/facebookresearch/perception_models/blob/main/LICENSE.PE) | About 87 MB (worked out from the [349 MB](https://huggingface.co/facebook/PE-Core-S16-384/tree/main) file) | [72.7](https://github.com/facebookresearch/perception_models) | [42.6](https://github.com/facebookresearch/perception_models) | Not stated | Best choice if the download must stay under 100 MB. I found no test on phone AI chips |
| Perception Encoder T/16, 384 px | Same | Not checked | [62.1](https://github.com/facebookresearch/perception_models) | [33.0](https://github.com/facebookresearch/perception_models) | Not stated | Too weak |
| MobileCLIP2 S2 (Apple) | [**Research only**](https://github.com/apple/ml-mobileclip/blob/main/LICENSE_MODELS) | About 99 MB (99.1 million numbers) | [77.2](https://github.com/apple/ml-mobileclip) | Not checked | Not checked | **Not allowed.** The licence is "exclusively for Research Purposes". Its code is MIT, which misleads people |
| jina-clip-v2 | [**CC BY-NC 4.0**](https://huggingface.co/jinaai/jina-clip-v2) | Not checked | Not checked | Not checked | 89 | **Not allowed** without a paid agreement, and too big |
| CLIP B/32, 256 px (LAION) | [MIT](https://huggingface.co/laion/CLIP-ViT-B-32-256x256-DataComp-s34B-b86K) | Not checked | [72.7](https://huggingface.co/laion/CLIP-ViT-B-32-256x256-DataComp-s34B-b86K) | Not comparable | Not stated | Its makers call any deployed use "currently out of scope". That is advice, not licence, but there are better ones |
| CLIP B/32 (OpenAI) | Weights not checked | Not checked | Not checked | Not checked | [English only](https://github.com/openai/CLIP/blob/main/model-card.md) | Same advice from its makers, and weaker |
| TinyCLIP | [MIT](https://github.com/wkcn/TinyCLIP/blob/main/LICENSE) | Not checked | [41 to 65](https://github.com/wkcn/TinyCLIP) | Not checked | Not stated | Too weak |

An independent test by Immich, a photo server, gives SigLIP 2 B/16 a score of 84.9 in English, against 82.3 for B/32 and 69.9 for OpenAI's CLIP B/32 ([table](https://docs.immich.app/features/searching)). In the same test B/16 scores 84.3 in German, 82.9 in French, 61.7 in Arabic and 27.9 in Hindi. So "many languages" does not mean equally good in all of them.

The models built into Windows or into some phones are not an option. Each device would have a different one, and lists of numbers from different models cannot be compared. Sharing the work between devices would then be impossible.

### Why not EmbeddingGemma 2 straight away

It is newer and may understand more. It can also shorten its lists to 256 numbers, which would make the stored results about a third of the size. But:

- One picture takes [119 ms on the graphics chip and 175 ms on the processor](https://huggingface.co/litert-community/embeddinggemma-2-text-vision-440m-litert-lm) of an S26 Ultra, including a short text. SigLIP 2 takes 13.7 ms on the graphics chip of an S26.
- Its card says ["Do not use float16"](https://gemma.ai/models/embeddinggemma/model-card-v2/), because answers can go wrong without an error. Graphics and AI chips often work in exactly that format.
- Its card gives no score for finding photos by description, so there is nothing to compare yet.

**Rule for step 1:** switch only if it puts the right photo in the first ten at least 5 percentage points more often than SigLIP 2 on our own test. Otherwise stay.

### Settings that must match exactly

If one of these is wrong, the search still answers, only worse. So they belong in the tests of step 3.

- Picture: squeezed to [224 by 224](https://huggingface.co/google/siglip2-base-patch16-224/raw/main/preprocessor_config.json) without keeping its shape, bilinear, turned the right way up first, colours from -1 to 1.
- Words: [lower case, then filled up to 64 pieces](https://arxiv.org/html/2502.14786v1).
- Both lists of numbers are scaled to length 1 before they are stored or compared.

### What is in the download

The words part of SigLIP 2 is large because of one table: [256,000 word pieces](https://arxiv.org/html/2502.14786v1) with 768 numbers each. It is only looked up, not calculated with.

| File | Size | For | State |
| --- | --- | --- | --- |
| Pictures, 16-bit, LiteRT | [185 MB](https://huggingface.co/litert-community/SigLIP2-base-patch16-224) | Phones with a suitable graphics or AI chip | Published |
| Pictures, 8-bit, LiteRT | About 95 MB | Other phones | We make it |
| Pictures, 8-bit, ONNX | [95 MB](https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX) | PCs without an AI chip | Published by a community group. Better to make our own |
| Pictures, mixed 8 and 16-bit, ONNX | About [93 MB](https://huggingface.co/qualcomm/SigLIP2) | PCs with an AI chip | We make it. The size is that of Qualcomm's version |
| Words, without the table, 8-bit | About 87 MB, once per app type | All | We make it |
| Table of word pieces, 8-bit | About 197 MB | All, the same file | We make it |
| Rules for splitting words | [4 MB](https://huggingface.co/google/siglip2-base-patch16-224/tree/main) | All, the same file | Published |

One device needs about 380 to 480 MB. The server keeps all of them: about 0.85 GB.

**Making it smaller.** The table is the place to save. Storing it with 4 bits saves about 98 MB. Keeping only the pieces of chosen languages saves more, and [others have done that](https://huggingface.co/alphaedge-ai/siglip2-base-patch16-512-eng-32768), but I found no measurements of the loss. Test the 4-bit table first, as it keeps all languages. The app reads the table straight from storage, so it takes little working memory.

## 2. What runs the model

### Android: LiteRT

| | LiteRT 2.5.0 | ONNX Runtime 1.32.0 |
| --- | --- | --- |
| Graphics chip | Yes, [measured on the S26](https://huggingface.co/litert-community/SigLIP2-base-patch16-224) | Not checked |
| Qualcomm AI chip | [Yes](https://developers.google.com/edge/litert/next/npu) | Yes, with a [separate package](https://central.sonatype.com/artifact/com.microsoft.onnxruntime/onnxruntime-android-qnn) |
| Samsung Exynos AI chip | [Yes, Exynos 2500 and 2600](https://developers.google.com/edge/litert/next/samsung) | Found only the old Android way (NNAPI), which is [deprecated since Android 15](https://developer.android.com/ndk/guides/neuralnetworks/migration-guide) |
| MediaTek AI chip | [Yes](https://developers.google.com/edge/litert/next/npu) | The same |
| Package size, all processor types together | 8.5 MB, and 6.2 MB more for graphics | 59 MB |

The package sizes are what the download servers report. Our release app is 21 MB today, so expect up to about 36 MB (estimate).

**Order on the phone:** graphics chip, then normal processor. The AI chip goes in front of them in step 10. The app tries each one with a built-in test picture and compares the answer with a stored one. If the difference is too big or it crashes, it remembers that and uses the next. This matters: with a library missing, LiteRT can [quietly use the normal processor and still report success](https://github.com/john-rocky/hf-to-litertlm/blob/main/docs/android-npu.md).

**The AI chip, by maker**

| Maker | What it takes | Cost and limits |
| --- | --- | --- |
| Qualcomm | Qualcomm's own libraries inside our app | About 21 MB for one chip generation if we prepare the model beforehand, or [111 MB](https://github.com/john-rocky/hf-to-litertlm/blob/main/docs/android-npu.md) to let the phone prepare it. Even the smaller one is as big as our whole app today. [The licence](https://softwarecenter.qualcomm.com/api/download/software/licenses/ai_model_hub/v1/LICENSE.pdf) allows them only as part of an app, and Qualcomm can end it at any time |
| Samsung Exynos | Listed as supported for the 2500 and 2600 | [No ready-made package](https://developers.google.com/edge/litert/next/npu). It has to be built from source on Linux. Do not start here |
| MediaTek | A small ready-made package (0.3 MB) | Which libraries of MediaTek's own it needs was not checked |

All need Android 12 or newer. Google suggests delivering these libraries [through Google Play](https://developers.google.com/edge/litert/next/npu). Our GitHub version cannot do that, so they would have to be inside it. They must not come from your server: Google Play [forbids](https://support.google.com/googleplay/android-developer/answer/16559646?hl=en) apps to fetch program code from elsewhere.

**Rule for step 10:** keep the AI chip only if a full run of 1,000 photos uses at least 30% less battery than the graphics chip, or if the graphics chip turns out not to work on a phone that matters.

### Windows: Windows ML

It is part of the Windows App SDK, which the app already uses in version 2.7.2 and carries with it. Our release build already contains `onnxruntime.dll` (23.6 MB) and `DirectML.dll` (18.7 MB). **It adds nothing to the app size.**

| Maker | Name of the part | Needs |
| --- | --- | --- |
| Intel | OpenVINO | [Core Ultra Series 1 or newer](https://www.intel.com/content/www/us/en/developer/articles/guide/windows-ml-support.html). By that rule **this laptop qualifies**, so it can be tested here |
| Qualcomm | QNN | [Snapdragon X Elite or X Plus](https://learn.microsoft.com/en-us/windows/ai/new-windows-ml/supported-execution-providers) |
| AMD | VitisAI | [Recent AMD drivers](https://learn.microsoft.com/en-us/windows/ai/new-windows-ml/supported-execution-providers). Models like ours are accepted in [mixed 8 and 16-bit form](https://ryzenai.docs.amd.com/projects/WinML/en/latest/model_support.html). Fully 8-bit is risky, see the biggest risk above |

- **These parts need Windows 11 24H2 or newer.** On older Windows, which our app supports, the normal processor is used.
- **Windows fetches the part itself**, from Microsoft, [80 to 120 MB per maker](https://learn.microsoft.com/en-us/windows/ai/new-windows-ml/windows-ml-eps-vs-bring-your-own). That is a connection our privacy policy does not mention. So ask once: "Windows can download a part from Microsoft to use this PC's AI chip. Your photos are not sent." No is a fine answer. Ask for the one part this PC needs with `FindAllProviders()` and `EnsureReadyAsync()`. Do not call `EnsureAndRegisterCertifiedAsync()`, which [downloads everything that fits](https://learn.microsoft.com/en-us/windows/ai/new-windows-ml/initialize-execution-providers).
- **No graphics chip on Windows in the first version.** It would need yet another file of about 186 MB, and Microsoft calls DirectML, the part we already have, "legacy". Look again if step 7 shows more than half a second per photo on an old PC.
- **Snapdragon PCs.** Our Windows app is built for x64 only and runs there in a compatibility mode. The [ONNX Runtime notes](https://onnxruntime.ai/docs/execution-providers/QNN-ExecutionProvider.html) say to use the ARM64 package for the AI chip. So it probably needs an ARM64 build of our app. I found no clear statement. Until then those PCs use the normal processor.

### Where the model comes from

**Your own server, when you switch photo search on.** Not inside the app, and not from Google, Microsoft or Hugging Face.

- Google Play allows [200 MB for the app itself](https://support.google.com/googleplay/android-developer/answer/9859372). The model is bigger. A GitHub download of 500 MB for each update would be worse.
- People who do not want photo search do not pay for it.
- The promise stays true that the app talks to your server only.
- A model is data, not program code. Google's rule names dex, JAR and .so files and says nothing about models, so check with Google before the Play release.

How: the files are attached to our release. `install.sh` puts them in a folder of the server, with an option to leave them out. The app gets them after signing in, over Wi-Fi unless told otherwise, and can continue a broken download. The size and BLAKE3 fingerprint of each file are fixed in the app. A changed file is refused, so not even the server can slip in another model.

## 3. When the work runs, and how long it takes

### Rules

| | New photos | Catching up |
| --- | --- | --- |
| Phone | In `PhotoBackup.run`, from the copy that is already open for upload. At 15% battery or less, or with battery saver on, later | Only while charging, not in use, not on mobile data |
| PC | Not needed when the phone did it | On mains power, after 5 minutes without input, with low priority |

- **Phone, catching up.** A second job next to `PhotoBackupJob`, with `setRequiresCharging`, `setRequiresDeviceIdle` and Wi-Fi if photos must be fetched. While charging, Android sets [no time limit](https://developer.android.com/topic/performance/power/power-details), except for apps it has put in the "restricted" group. A job can still be [stopped after 10 minutes](https://developer.android.com/reference/android/app/job/JobScheduler), so store results every 78 photos and go on from there. Pause when Android reports that the phone is getting warm.
- **PC.** The sync program starts the app without a window for this work and stops it when you come back. The sync program itself stays small. It must not collide with `SingleInstanceService`.
- **"Do it now"** in the settings of both apps, for people who do not want to wait for the night.
- **Who does what.** The phone starts with the newest photos, the PC with the oldest, and both look for new results of the other between batches. If both do the same photo, nothing breaks.

### Where the photo is read from

This decides the total time, so the order is fixed:

1. The original on this device: the phone's own copy, or the PC's synced folder. `records.json` already links each backed-up photo to its fingerprint. On the PC, check the fingerprint of the local file first.
2. A small sealed preview from the drive (step 11). The model only looks at 224 by 224 pixels.
3. The full photo from the server. It is opened in memory and never written to disk, as today.

### Time for 10,000 photos

| Device | Model, per photo | Opening the photo | Total |
| --- | --- | --- | --- |
| S26 with Snapdragon | 13.7 ms graphics chip, 6.9 ms AI chip ([published](https://huggingface.co/litert-community/SigLIP2-base-patch16-224), one phone) | 40 to 80 ms (estimate) | **8 to 17 minutes (estimate)** |
| S26 with Exynos | 15 to 40 ms (estimate, no figure found) | 40 to 80 ms (estimate) | **10 to 20 minutes (estimate)** |
| Older phone, normal processor | 0.3 to 1.2 s (estimate) | 0.15 to 0.3 s (estimate) | **1¼ to 4 hours (estimate)** |
| PC with an AI chip | 5.5 ms on a Snapdragon X Elite ([published](https://huggingface.co/qualcomm/SigLIP2)), 10 to 30 ms on Intel (estimate) | 36 to 57 ms (measured here, one made-up 12-megapixel JPEG) | **7 to 15 minutes (estimate)** |
| PC without one | 0.1 to 0.3 s (estimate) | About 0.1 s (estimate) | **35 to 70 minutes (estimate)** |

**What the processor estimates rest on.** The picture part of EmbeddingGemma 2 is about twice as large as ours. From [its published table](https://huggingface.co/litert-community/embeddinggemma-2-text-vision-440m-litert-lm), taking the text time off, it needs about 0.15 s on the processor of an S26 Ultra, 0.27 s on a new Dell laptop and 1.6 s on a Raspberry Pi 5, which I use as a stand-in for an old phone. I expect ours to need about half. I found no published processor speed for our model.

**If photos come from the server** (estimate, 4 MB per photo, 40 GB in all): about 1 h 50 min at 50 Mbit/s, 55 min at 100 and 18 min at 300. With small previews at about 30 KB it would be 300 MB, less than a minute at 100 Mbit/s.

**Battery** (estimate): 10,000 photos on an S26 cost about 5% of a charge. A normal day of 20 photos cannot be noticed.

## 4. How the results are stored

### Recommendation

Sealed packs in their own small list on the server, not in the files' details and not as ordinary files. Each photo is known by the fingerprint of its contents, not by its name or number.

### Why not somewhere that exists already

- **In each file's details, like the star.** Every photo would get a new version. That fills its version history, tells all devices to look again, and makes the phone throw away and remake its previews, which are stored per version (`Thumbnails.key`). It also adds more than 1 KB per photo to every full listing.
- **As hidden files in a folder.** The sync program would put them on the PC's disk unsealed. They would show in Files, Trash and Activity, and each change would keep an old version for 30 days or more.

### One photo: 832 bytes

| Part | Bytes |
| --- | --- |
| Fingerprint of the contents (BLAKE3, already in the sealed details of each file) | 32 |
| 768 numbers, one byte each | 768 |
| Scale of the numbers | 4 |
| Kind: photo or video | 2 |
| Second in the video | 2 |
| Where it was taken | 8 |
| Spare, always zero | 16 |

The place is not needed for the first version of the search. It goes in from the start because the photo is open anyway, and reading it later would mean fetching every photo again. The date does not belong here: uncommitted work is adding it to each file's sealed details right now (`taken_at` in `metadata.rs`), and one home for it is enough.

One byte per number is enough in principle: a [test with text](https://huggingface.co/blog/embedding-quantization) kept about 97% of the search quality. Step 1 checks it for photos.

### One pack

- A header of 64 bytes (`PS01`, model number, numbers per photo, count), then the photos. All numbers are little-endian.
- Filled with zeros up to 64, 128, 256 or 512 KiB or 1 MiB. A full pack holds 1,260 photos. 1 MiB is also the size of a piece of a normal file, so the existing upload route and its 2 MiB limit fit.
- 10,000 photos: 8 packs, 8.4 MB. 100,000 photos: 80 packs, 84 MB.

### Sealing

- **Key:** `blake3::derive_key("opsdesk-drive 2026-12 photo search v1", master_key)`. The same pattern as `node_auth.rs` and `freshness.rs`, with a name of its own.
- **Cipher:** the existing `encrypt_bytes_with_aad` (AES-256-GCM). The bound data is `opsdesk-photo-search-v1` and the ID of the pack. The server cannot change a pack, make one up, or pass one off as another.
- **No post-quantum envelope is needed.** File details use one because they are sealed to a public key. Here the key is secret on both sides, and AES-256 is regarded as strong enough against quantum computers.
- **After a lost device,** the vault gets new keys. Packs are then opened with the current key first and older ones next, as file details are today. The next clean-up seals them with the current key.
- **On the device,** keep the packs exactly as they came, still sealed. Rust opens them into memory for a search. Do not use `SealedFile` for this: it would seal them a second time and make each search wait for the phone's key store.
- **Sign-out** deletes the packs from the device. **The app lock** clears the opened ones from memory, in `forgetDrive()`.

These lists are nearly as private as the photos, as they say what is in them. They must never be in a log, a problem report or a backup by Android.

### Several devices at once

1. A pack is never changed. A device only adds packs with a random ID. So two devices cannot overwrite each other.
2. To read, take all packs together. If a photo is in two of them, use either.
3. **Clean-up** joins small packs into full ones. The device uploads the new pack and names the ones it replaces. The server does both in one step, and answers 409 if one of those is already gone. The device then reads the list again and starts over. So two clean-ups cannot lose or double anything.
4. When a pack disappears from the server, a device checks its own copy. Photos that are in no other pack go into its next one. This also repairs the list after the server was restored from an old backup.

### What happens when

| Event | Result |
| --- | --- |
| Renamed, moved or starred | Nothing to do, as the contents are the same |
| Changed | New fingerprint, so it is looked at again. The old entry is removed at the next clean-up |
| Same photo twice | One entry serves both |
| In the Trash | Not shown. The entry stays, so restoring costs nothing |
| Deleted for good | Its entry goes at the next clean-up |
| A photo cannot be opened | Remembered on that device only. A PC that cannot open HEIC must not stop the phone from trying |
| New model | New packs with another model number, next to the old ones. The old model stays in use until 95% of the photos are done. Then the app switches. Delete old packs 90 days later, so that devices with an old app keep working |
| The server shows an older copy of the drive | No clean-up until you decide, as with everything else |

Clean-up removes entries only for photos that are neither in the drive nor in the Trash. It refuses if more than a fifth would go. A mistake here costs time, never photos.

### On the server

One table, in the next free migration: `photo_search_packs (id, blob_id, size_bytes, created_at)`. Three requests, all behind the sign-in:

- `GET /api/v1/photo-search/packs`: the list.
- `POST /api/v1/photo-search/packs`: add one, with `replaces` for a clean-up. The same ID again is a repeat, not an error.
- `DELETE /api/v1/photo-search/packs`: remove all, when you switch photo search off and erase it.

The contents go through the existing `/blobs`. **Five places list which blobs are in use, and each must learn about this table.** Miss one and the packs get deleted, are not backed up, or stay behind:

| Place | If forgotten |
| --- | --- |
| `gc.rs`, `referenced` | Packs are deleted as unused after a week |
| `routes.rs`, `put_blob` | A stored pack can be replaced |
| `backup.rs`, `needed_blobs` | Backups lack the packs. The table itself is copied without a change |
| `usage.rs` | The space is not counted |
| `delete_account.rs`, `TRUNCATE` | Packs survive the deletion of the account |

### What the server can still learn

| It sees | It can conclude |
| --- | --- |
| Number and rounded size of the packs | Roughly how many photos and videos you have. It can already guess that from file sizes |
| When packs arrive and from which sign-in | When a device was charging at night and did the work |
| Which files a device fetches in a row while catching up | Which of the sealed files are photos. The photo grid on a new phone shows the same today. Reading originals on the device avoids it |
| Which photos you open right after a search | That these belong together, not why |
| The download of the model | That photo search is on |

It does not learn the words you search, how many results there were, or anything about what is in a photo.

It can hold back packs or show old ones. Then photos are missing from the results and get looked at again. It cannot make a wrong photo show up.

## 5. The search

### On the device

1. The app loads the words part of the model when you tap the search field, not before.
2. Your words become 768 numbers: about 1 to 2 ms on a Qualcomm AI chip ([published](https://huggingface.co/qualcomm/SigLIP2)), 30 to 100 ms on a normal processor (estimate). Add 0.3 to 2 seconds for loading the first time (estimate).
3. Compare with every photo, one after the other. **100,000 photos took 8 ms here**, on one processor core, and 16 ms without the faster instructions of newer processors. On a phone I expect 15 to 40 ms (estimate). So no special search index is needed. Ente, which does the same, names [less than half a second for 100,000](https://ente.com/blog/tech/sqlite-objectbox-isar) on middle-class phones.
4. Join the fingerprints to the files that are in the drive now.

100,000 photos take about 80 MB of memory while you search. Release it five minutes after the last search.

**Where to stop.** Every photo gets a score, also for nonsense words. SigLIP is trained to answer "does this fit, yes or no", so one fixed limit should work better than with CLIP. Step 1 finds the limit. Show what is above it as results, and a small group just below it under "Less sure".

### What goes where in the code

| Part | Where | Why |
| --- | --- | --- |
| Packs, sealing, clean-up, search, splitting words, shrinking the picture to 224 by 224 | Rust, a new `crates/drive-core/src/photo_index.rs` and `crates/drive-ffi/src/photo_index.rs` | Must be exactly the same on both platforms |
| Running the model, opening the photo file, deciding when to work | Kotlin and C# | Different on each platform |

`names.rs` has to keep the content fingerprint of each file, which it opens today and throws away. The search can then return file IDs directly, without a new field in `NodeSummary`. Take fingerprints only from details that are proven to come from you.

Recognise photos by the first bytes of the file, not by the stored type. The sync program has stored every file as an unknown kind, so photos added from a PC would otherwise be skipped. Uncommitted work (`media.rs`) now tells the kind from the name, but what is already stored may stay unknown.

### Android

- **A search button on the Photos tab.** Today it is only on Files and Starred, and looks at names only.
- Results in the same grid as the photos, best first. Below them, files whose name contains the words.
- "3,412 of 10,000 photos can be searched so far", with "Do it now".
- "Similar photos" in the opened photo. It needs no words, so it is nearly free.
- Settings: on or off, size of the download, progress, "Erase photo search data".
- Never save what was typed. The app already takes care of this for the name search.

### Windows

- Use the existing search box. Show "Photos that match" above the files found by name, in the existing grid.
- The same settings as on the phone, and the question about the AI chip.
- A photo page is its own project (P10 in `google-comparison.md`) and does not block this.

### Small previews matter more here than anywhere else

Results come from the whole drive, not from the last few days. For every photo without a preview on the device, the phone fetches the full original today. The PC does so always, and remembers only 64. A page of 60 results can mean 240 MB. So step 11 stores a small sealed preview of each photo in the drive. It makes results appear quickly and lets any device catch up without fetching originals.

## 6. The steps

Each step can be tested and shipped without the next one. Nothing shows in the apps before step 7. The PC comes first: it does the heavy catching up, needs no new package, and this laptop has an AI chip.

| # | Step | How to test it |
| --- | --- | --- |
| 1 | **Trial on this laptop, outside the repository.** Convert SigLIP 2. Compare the full version, 8-bit, mixed and the 4-bit word table. Compare with EmbeddingGemma 2. Find the limit for "nothing found" | 500 or more of your own photos and 50 searches with known answers, in the languages you use. Everything stays on the laptop. **Go on only if** the small versions lose at most 2 percentage points for "right photo in the first ten", and their numbers agree with the full version to 0.98 or better. These two limits are my proposal |
| 2 | **Packs in Rust:** format, sealing, joining, clean-up | Write and read back. Every flipped byte, swapped ID and wrong key is refused. Older keys still open. A stored sample file guards the format |
| 3 | **Search in Rust:** splitting words, shrinking the picture, comparing, limit | The same results as the reference from step 1 for 100 texts in several languages and 20 pictures. 100,000 made-up photos in under 50 ms here |
| 4 | **Server:** table, three requests, the five places | Tests like those in `crates/drive-server/tests`: two clean-ups at once, unused files are cleaned but packs stay, backup and restore, deleted account leaves nothing, no access without signing in |
| 5 | **Connection for the apps** (`drive-ffi`), and fingerprints in `names.rs` | Two pretend devices with overlapping photos: nothing lost, nothing double after clean-up. Then rename, change, trash, restore, delete, new vault keys, restored old backup |
| 6 | **Model from the server:** `install.sh`, download in the core, fingerprint check | One changed byte is refused. A broken download goes on. A server without the files gives a clear message |
| 7 | **Windows with the normal processor:** work in the background, search box, settings | The same first ten as in step 1. Pull the plug: it stops. Touch the mouse: it stops. Measure time and memory for 1,000 photos |
| 8 | **Windows with the AI chip** | On this laptop with and without the part from Microsoft. Say no to the question. Compare results with step 7 and time for 1,000 photos |
| 9 | **Android with graphics chip and processor:** work after backup, catching up, search on the Photos tab | Emulator for the logic. Then your S26: 1,000 photos, time, battery and warmth. Stop the job halfway: it goes on where it was. Flight mode, app lock, sign-out |
| 10 | **Android AI chip,** Snapdragon first | 1,000 photos with and without. Apply the 30% rule from part 2. Exynos only after that |
| 11 | **Small sealed previews in the drive** | A new phone shows 60 results without fetching one original. Numbers made from previews agree with those from originals to 0.98 |
| 12 | **Dates and places:** "Lisbon 2024", "last summer" | Fixed list of phrases with known answers, with photos taken just before and after midnight. `taken_at` is the clock time of the place, without a time zone |
| 13 | **Text in photos,** such as receipts | A plan of its own |

**Before the release that contains step 7:** change `store/privacy-policy.md`. It must say that photo search exists, that its sealed results are on your server, and that Windows may fetch a part from Microsoft. Check the data safety form of Google Play as well.

### Faces: what they would need later

- **Two more models:** one that finds faces and one that turns a face into numbers. Many well-known ones are for research only; the InsightFace collection is [reported to be](https://feed.nuget.org/packages/FaceAiSharp.Models.Scrfd.2dot5g_kps/0.20230205.2/License). A candidate is [SFace](https://huggingface.co/opencv/face_recognition_sface) from OpenCV, listed as Apache 2.0. Its training data still has to be checked.
- **Grouping** that several devices can add to, and names, merges and splits that you make by hand. Those are your own work and must not be lost, so the simple "add a pack" rule is not enough.
- **A second look at every photo,** larger than the 384 pixels of the previews. Small faces are lost there.
- **Legal care.** Face data has special protection in many countries. It should be off until you ask for it, and easy to erase.
- **Not on Qualcomm's AI chip without checking.** The licence of its libraries lists biometric uses among the forbidden ones.

## 7. What stays behind Google Photos

- **People and pets by name.** Nothing until faces are done, and pets need more than that.
- **Text in photos.** Google [finds words inside pictures](https://support.google.com/photos/answer/15235862?hl=en&co=GENIE.Platform%3DAndroid). Ours will not until step 13. The model may match a big sign by luck.
- **Talking to your library.** "What did we eat in Lisbon?" needs a far bigger model. Ours finds photos but does not answer questions.
- **Exactness.** It is weak at counting, at "without", at left and right, and at who does what to whom. "Two dogs" also finds one dog. Expect good results for things and scenes, and misses for fine detail.
- **Places** only for photos that carry their position, and only after step 12.
- **Videos** by one picture from the start. A dog that appears later is not found.
- **Languages** are uneven, as the scores in part 1 show.
- **The start.** Google has your results at once. Ours need a night on the charger, and photos that exist only on the server have to be fetched first.
- **Old devices** are slow at catching up, need up to 480 MB for the model, and search only once that is there.
- **Only in our two apps.** There is no browser version and no iPhone app.
- **No improving by itself.** Google learns from very many people. Ours gets better only when we ship a new model, and then every photo is looked at again.

What Google does not offer in return: the service that stores the photos cannot know what is in them or what you look for.

## Downloads that need your OK

Nothing on this list has been downloaded. Sizes are what the sites report.

| What | From | Size | For step |
| --- | --- | --- | --- |
| SigLIP 2 B/16, original, with its word rules | huggingface.co/google/siglip2-base-patch16-224 | 1.54 GB | 1 |
| SigLIP 2 pictures part for LiteRT, 16-bit | huggingface.co/litert-community/SigLIP2-base-patch16-224 | 185 MB | 1, 9 |
| SigLIP 2 for ONNX, 8-bit, community version, to compare with ours | huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX | 95 MB pictures, 283 MB words | 1 |
| EmbeddingGemma 2, words and pictures | huggingface.co/litert-community/embeddinggemma-2-text-vision-440m-litert-lm | 388 MB | 1 |
| Python tools to convert models (PyTorch, LiteRT and ONNX converters) | pypi.org | Not checked, probably some GB | 1 |
| A Rust library for splitting words, still to be chosen | crates.io | Not checked, small | 3 |
| Intel's part for Windows ML, installed by Windows | Microsoft | About 80 to 120 MB | 8 |
| LiteRT 2.5.0 and its graphics part | dl.google.com (Google's Maven) | 8.5 MB and 6.2 MB | 9 |
| LiteRT part for Qualcomm 2.5.0 | dl.google.com | 0.6 MB | 10 |
| Qualcomm's own libraries 2.53.0, under Qualcomm's licence | Maven Central, com.qualcomm.qti:qnn-runtime | 84 MB | 10 |

The models for step 1 come to about 2.5 GB. Without the community version it is 2.1 GB.

## What could not be verified

- **How much rounding harms the answers** of SigLIP 2, on any chip. The page with the S26 speeds gives no accuracy for the AI chip.
- **Any speed on the Exynos 2600,** and whether its graphics chip runs this model well.
- **Speed of our model on normal processors and on Intel and AMD AI chips.**
- **Whether our x64 Windows app reaches the AI chip of Snapdragon PCs.**
- **Whether Google Play has rules for models fetched from a private server.** The rule on program code does not mention them.
- **How well the 4-bit or shortened word table works.**
- **Battery use.** I found no figures.
- **The training data of SigLIP 2.** Google calls it WebLI and says it comes from web pages. Who owns the pictures in it is not something the licence settles.
- **A public set of test photos with a clear licence.** The one with many languages, Crossmodal-3600, is marked "other" on Hugging Face. So step 1 uses your own photos.

The legal remarks here are my reading of the licence pages, not legal advice.

## How the measurements here were made

- **Search:** 100,000 made-up lists of 768 one-byte numbers, a small Rust program, one core, middle of 15 runs, including picking and sorting the best 500. 7.7 ms with AVX2, 15.9 ms without.
- **Opening a photo:** a made-up picture of 4000 by 3000 as a JPEG of 2.1 MB, opened with Windows' own decoder, middle of 12 runs. 36 ms when shrunk to 512 wide, 57 ms in full size. Real photos have more detail and take longer.

Both ran in a temporary folder outside the repository.
