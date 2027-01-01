use super::process::Profile;
use super::*;
use coop_process_guard::BrowserPipe;

// The encoder has its own blank page and profile. Guest navigation cannot replace it or read frames.
pub(super) struct Recording {
    encoder: BrowserPipe,
    _profile: Profile,
    failed: bool,
}

fn evaluate(pipe: &mut BrowserPipe, expression: String) -> Result<Value, String> {
    let mut reply = pipe.call(
        "Runtime.evaluate",
        json!({
            "expression":expression, "awaitPromise":true, "returnByValue":true, "timeout":6000
        }),
    )?;
    if reply.get("exceptionDetails").is_some() {
        return Err("Encoder failed".into());
    }
    Ok(reply["result"]["value"].take())
}

impl Recording {
    pub(super) fn start(
        home: &Path,
        page: &mut BrowserPipe,
        options: &Value,
    ) -> Result<Self, String> {
        let fps = options["fps"].as_u64().ok_or("No frame rate")?;
        let init = json!({"width":WIDTH,"height":HEIGHT,"fps":fps,"bitrate":options["bitrateBps"]});
        // A slow screenshot must not consume the encoder's first-frame deadline.
        let first = page.call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":90}),
        )?;
        let (encoder, profile) = Profile::launch(home, |encoder| {
            evaluate(encoder, format!("({ENCODER})({init})"))?;
            // Accept a browser candidate only once it produces an encoded frame.
            evaluate(encoder, format!("draw({}).then(()=>ready)", first["data"]))?;
            Ok(())
        })?;
        page.call(
            "Page.startScreencast",
            json!({
                "format":"jpeg","quality":90,"maxWidth":WIDTH,"maxHeight":HEIGHT,
                "everyNthFrame":1
            }),
        )?;
        Ok(Self {
            encoder,
            _profile: profile,
            failed: false,
        })
    }

    pub(super) fn frame(&mut self, page: &mut BrowserPipe, params: &Value) {
        if page
            .call(
                "Page.screencastFrameAck",
                json!({"sessionId":params["sessionId"]}),
            )
            .is_err()
            || (!self.failed
                && evaluate(&mut self.encoder, format!("draw({})", params["data"])).is_err())
        {
            self.failed = true;
        }
    }

    pub(super) fn finish(mut self, page: &mut BrowserPipe, discard: bool) -> Result<Value, String> {
        page.call("Page.stopScreencast", json!({}))?;
        if discard {
            return Ok(Value::Null);
        }
        if self.failed {
            return Err("Interrupted recording".into());
        }
        let size = evaluate(&mut self.encoder, "finish()".into())?
            .as_u64()
            .filter(|n| (1..=50 * 1024 * 1024).contains(n))
            .ok_or("Invalid recording")?;
        // Each non-final chunk ends on a base64 boundary, well below the pipe's frame limit.
        const CHUNK: usize = 3 * 1024 * 1024;
        let mut data = String::with_capacity(size.div_ceil(3) as usize * 4);
        for offset in (0..size as usize).step_by(CHUNK) {
            let part = evaluate(&mut self.encoder, format!("readPart({offset},{CHUNK})"))?;
            data.push_str(part.as_str().ok_or("Invalid video chunk")?);
        }
        let mut result = json!({"mimeType":"video/webm"});
        result["data"] = Value::String(data);
        Ok(result)
    }
}

const ENCODER: &str = r#"({width,height,fps,bitrate}) => {
  const canvas=document.createElement("canvas");
  canvas.width=width;
  canvas.height=height;
  const ctx=canvas.getContext("2d",{alpha:false});
  const stream=canvas.captureStream(fps);
  const recorder=new MediaRecorder(stream,{mimeType:"video/webm;codecs=vp9",videoBitsPerSecond:bitrate});
  const chunks=[];
  let size=0, failed=false, video;
  const stopped=new Promise(resolve=>recorder.onstop=()=>{
    clearInterval(refresh);
    stream.getTracks().forEach(track=>track.stop());
    resolve();
  });
  globalThis.ready=new Promise((resolve,reject)=>{
    const timer=setTimeout(()=>reject(Error("no encoded frame")),4000);
    recorder.onerror=()=>{failed=true; reject(Error("encoder failed"))};
    recorder.ondataavailable=({data})=>{
      if(!data.size) return;
      size+=data.size;
      if(size<=50*1024*1024) chunks.push(data);
      else if(recorder.state!=="inactive") recorder.stop();
      clearTimeout(timer);
      resolve();
    };
  });
  globalThis.draw=async jpeg=>{
    if(recorder.state==="inactive") throw Error("recording ended");
    const image=new Image();
    image.src="data:image/jpeg;base64,"+jpeg;
    await image.decode();
    ctx.drawImage(image,0,0,width,height);
  };
  globalThis.finish=async ()=>{
    recorder.stop();
    await stopped;
    if(failed) throw Error("recording interrupted");
    video=new Blob(chunks,{type:"video/webm"});
    return size;
  };
  globalThis.readPart=(offset,length)=>new Promise((resolve,reject)=>{
    const reader=new FileReader();
    reader.onerror=()=>reject(reader.error);
    reader.onload=()=>resolve(reader.result.split(",")[1]);
    reader.readAsDataURL(video.slice(offset,offset+length));
  });
  recorder.start(250);
  // Static pages still need timestamps.
  const refresh=setInterval(()=>ctx.drawImage(canvas,0,0),200);
}"#;
