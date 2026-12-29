# Using the phone's AI chip, graphics chip and Gemini Nano

29 December 2026. Research only: nothing was built or run on a phone.

**[D]** documented by the maker. **[M]** measured or reported by someone else. **[E]** my estimate, can be wrong by a factor of two.

## For the owner

- **Photo search already runs fully on your phone**, on its ordinary processor. A faster chip would not find better photos, only finish sooner.
- **The gain is small.** For 10,000 photos, perhaps 10 to 20 minutes, once, while charging. For 20 new photos a day, a few seconds. [E]
- **Your phone probably has Samsung's own chip** (Exynos), if it is an S26 or S26+ bought outside North America, China and Japan. On that chip, Google's graphics engine has open crash reports, and Samsung's kit for the AI chip cannot be downloaded at the moment.
- **Gemini Nano could add something new:** describing a photo aloud, or answering a question about it. Photos stay on the phone, but Google receives usage figures. Today the app promises that nobody does. That is your decision.
- **My advice:** first measure on your phone and remove waiting time in our own code. Then decide about "Describe this photo". Leave the AI chip alone for now.

**To check your chip:** Settings > About phone > Model number. SM-S942B was reported [with the Exynos 2600](https://github.com/google-ai-edge/LiteRT/issues/13366). [M]

## Where the earlier plan is out of date

| Plan says | Now |
| --- | --- |
| LiteRT, graphics chip first | ONNX Runtime on the processor was built. For an Exynos S26 that was the safer choice |
| S26 with Exynos: 15 to 40 ms on the graphics chip | Nothing supports this. There are crash reports instead (part 1) |
| Qualcomm AI chip needs a separate ONNX package | Qualcomm now has a [1.6 MB add-on](https://repo1.maven.org/maven2/com/qualcomm/qti/onnxruntime-android-qnn/2.6.0/) for the normal engine, [version 1.24.1 or newer](https://github.com/onnxruntime/onnxruntime-qnn/releases). We use 1.32.0. Its large libraries come on top [D] |
| Exynos AI chip: build it on Linux | Still true, but the kit's download has been refused since mid-December |
| Models built into phones are no option | Still true, though Google now offers one for search (part 3) |

Also: our "8-bit" picture file stores only its weights in 8 bits. The rest is full precision (I looked inside a local copy with the same file sizes). It is not the fully 8-bit kind that AI chips prefer.

## 1. Graphics chip

**Best way today: LiteRT, on Snapdragon phones only.** ONNX Runtime can reach Android graphics chips [through WebGPU](https://onnxruntime.ai/docs/execution-providers/WebGPU-ExecutionProvider.html), but I found no ready Android package, so we would have to build and maintain it. [D]

| Question | Answer |
| --- | --- |
| Speed | [13.7 ms per photo](https://huggingface.co/litert-community/SigLIP2-base-patch16-224) on a Snapdragon S26, after 1.9 s of loading [M]. For the processor I found no figure for our model. A similar one took [55 ms](https://developer.arm.com/ai/models/hugging-face/Arm/vit-b-16-int8-xnnpack-executorch-vivo-x300/vit-b16-int8-pte) on a vivo X300 with another engine [M]. I expect 60 to 150 ms for ours [E] |
| Phones | Also a Pixel 8a, without a time [M] |
| Size | Up to 15 MB more app (package sizes from the plan), and a 185 MB picture file next to today's 101 MB, which stays as the fallback |
| Conversion | Already done and published under Apache 2.0. Three parts had to be rewritten, or the chip gave wrong answers without an error [M] |
| Accuracy | The page reports practically the same answers as the original [M]. Ours agrees with the original to 0.993 or better (our plan) |
| Index photos again? | Probably not: same model, same 768 numbers [E]. Require 0.98 agreement on test photos first |

**Exynos 2600:**

- Google's engine for language models [fails to start on the graphics chip](https://github.com/google-ai-edge/LiteRT-LM/issues/2114). Open since April, no answer from Google. [M]
- Another report counts [55 crashes in 102 runs](https://github.com/google-ai-edge/LiteRT-LM/issues/4423). It was closed without a stated fix. The WebGPU variant had none in 68. [M]
- LiteRT 2.5.0 (17 December) contains [one fix for Samsung graphics chips](https://github.com/google-ai-edge/LiteRT/releases). It cured [wrong answers on a Galaxy A55](https://github.com/google-ai-edge/LiteRT-LM/issues/2611). [M]

These reports are about other models, so ours might work. But such a crash closes the whole app, so any trial must run in a separate process.

## 2. AI chip

**Snapdragon**

- [6.9 ms per photo](https://huggingface.co/litert-community/SigLIP2-base-patch16-224) against 13.7 on the graphics chip [M]. Qualcomm lists [2.1 to 3.3 ms](https://huggingface.co/qualcomm/SigLIP2) for its own versions [M].
- **Size:** about [111 MB](https://github.com/john-rocky/hf-to-litertlm/blob/main/docs/android-npu.md) of libraries if the phone prepares the model itself [M]. About 21 MB (plan) if we prepare it for each chip generation. Our app is 37 MB.
- **Licence:** Qualcomm's [AI Hub licence](https://softwarecenter.qualcomm.com/api/download/software/licenses/ai_model_hub/v1/LICENSE.pdf) allows the libraries only inside an app, forbids biometric uses (so no face search), and can be ended at any time. I did not check that the Maven package has the same licence. [D]
- **Stability:** with one library or setting missing, it [silently uses the processor](https://github.com/john-rocky/hf-to-litertlm/blob/main/docs/android-npu.md) and reports success. [M]

**Exynos 2600**

- LiteRT supports it, but [without a ready package](https://developers.google.com/edge/litert/next/npu). [D]
- The library on the phone's side is [already installed on Exynos phones](https://raw.githubusercontent.com/google-ai-edge/LiteRT/main/litert/vendors/samsung/README.md), so the app would hardly grow. The model must be prepared on Linux with Samsung's kit. Google's own [overview page](https://developers.google.com/edge/litert/next/samsung) says the phone can do it too; the two disagree. [D]
- The kit's download [answers "403"](https://github.com/google-ai-edge/LiteRT/issues/13366). Unsolved on 24 December. [M]
- I found no speed and no licence text.

**GitHub or Google Play:** LiteRT's AI chip support needs [Android 12](https://developers.google.com/edge/litert/next/npu). Play can give each phone [only the parts for its chip](https://developer.android.com/google/play/on-device-ai). The GitHub APK would carry all of them. [D]

**Worth it? No.** On the published figures it saves about 70 seconds per 10,000 photos over the graphics chip. Battery could be a reason; I found no figures.

| 10,000 photos already on a Snapdragon S26 [E] | Total |
| --- | --- |
| Processor, as today | 17 to 38 minutes |
| Processor, opening the next photo meanwhile | 10 to 25 minutes |
| Graphics chip | 9 to 16 minutes |
| AI chip | 8 to 14 minutes |

This assumes the plan's estimate of 40 to 80 ms to open a photo.

## 3. Gemini Nano (ML Kit GenAI)

| Part | State | For us |
| --- | --- | --- |
| [Prompt](https://developers.google.com/ml-kit/genai/prompt/android) (text and pictures) | Core is finished. Fixed answer formats are experimental | The one to use |
| [Image Description](https://developers.google.com/ml-kit/genai/image-description/android) | Beta, one short English sentence | Prompt does more |
| [Embeddings](https://developers.google.com/ml-kit/genai/embedding/android) | Preview, needs a Google account in a test programme | No |
| [Decisions](https://developers.google.com/ml-kit/genai/decision/android) | Alpha | No |

Documented rules [D]:

- **Phones:** S25 and S26 are [listed](https://developers.google.com/ml-kit/genai), without a word on Exynos or Snapdragon. Not with an unlocked bootloader. The app must ask each phone.
- **Languages:** depend on the phone. Only a search result, not the current page, named English and Korean as tested for Prompt.
- **Foreground only**, except Embeddings. So it cannot describe 10,000 photos overnight.
- **Quota:** per app, possibly per day, without numbers.
- **[Terms](https://developers.google.com/ml-kit/genai-terms):** no preview or experimental parts in a released app, and no apps likely to be used by under-18s. That matters if families use the drive.

**What leaves the phone?** Photos, questions and answers do not, [says Google](https://developers.google.com/ml-kit/terms). Usage figures do: [phone model, app name and version, sizes of input and output, errors, and an installation number](https://developers.google.com/ml-kit/android-data-disclosure). No off switch is documented, and we must tell users. Our privacy policy says "no telemetry" and "connects only to your own server", so it would have to change. [D]

**Outside Google Play?** I found no rule against it and no promise. It needs Google's AICore app; without it there is an [error](https://developers.google.com/android/reference/com/google/mlkit/genai/common/GenAiException.ErrorCode). So expect nothing on phones without Google software.

**Embeddings in detail:** EmbeddingGemma 2, text and pictures, 768 numbers (or 512, 256, 128), background work allowed. Lists from different model versions cannot be compared, and Google can retire a version, which forces a new index. Nothing is promised about matching a PC. They can never be compared with our present lists, although both have 768 numbers. [D]

**Which features help?**

- **"Describe this photo":** yes, above all for blind users. Android's screen reader has descriptions too, but its detailed ones go to Google's servers (2024, seen in search results only).
- **"Ask about this photo":** nearly free once the first exists.
- **"Beach photos from last summer":** no. Ordinary code can recognise dates, on every phone and on Windows, without Google.

## 4. Samsung

I found nothing usable. The Neural SDK is [closed to outside developers](https://developer.samsung.com/neural) [D]. I found no public Galaxy AI interface for other apps. Exynos AI Studio is described as [given to customers](https://semiconductor.samsung.com/news-events/tech-blog/unpacking-samsungs-comprehensive-on-device-ai-sdk-toolchain-strategy) [D]. The routes on a Samsung phone are Google's.

## 5. Recommendation

1. **First, small:** record how long opening and recognising take, and open the next photo while the current one is recognised. Mostly one file (`PhotoFinder.kt`), no new library, helps every phone. Risk: a little more memory.
2. **Second, medium, only with your yes:** "Describe this photo" and "Ask", with the Prompt part. Off by default, with a plain notice about Google's usage figures, and hidden where unavailable. Risks: wrong descriptions, quota, the under-18 rule.
3. **Later, medium to large, only if step 1 shows that recognition is the slow or hot part:** LiteRT on Snapdragon graphics chips, tried in a separate process and checked against a test photo. Not on Exynos while the reports above are open.
4. **Not worth it now:** the AI chip on either phone, Embeddings, Image Description, Decisions, waiting for Samsung.

**Needs your real phone:** the model number; 1,000 photos with time, battery and warmth, before and after step 1; whether Gemini Nano answers in an app installed from GitHub, in which languages and how fast; later, whether the graphics chip runs without crashing.

## Not settled

- Speed and battery use of our model on your phone, on any of its chips.
- Which Gemini Nano version the S26 has: Google's list says 4, an [August article](https://www.netzwelt.de/news/257922-google-bestaetigt-gemini-nano-4-selbst-samsung-galaxy-s26-ultra-geht-leer.html) says 3.
- Whether ML Kit's reporting part may be removed, as we did with ONNX Runtime's.
- Which countries got which S26 chip: from the earlier plan and search results, not from Samsung.
