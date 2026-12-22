// Shared low-latency live video player: WebRTC -> MSE over WebSocket -> MP4.
// Served at /static/player.js for home.html and frame.html, and inlined into
// cameras.html when served as a self-contained MCP Apps resource.
(function (global) {
  const activePlayers = new Map();

  function stop(videoEl) {
    const player = activePlayers.get(videoEl);
    if (player) {
      activePlayers.delete(videoEl);
      player.stop();
    }
    videoEl.srcObject = null;
    videoEl.removeAttribute("src");
    videoEl.load();
  }

  function start(videoEl, opts) {
    stop(videoEl);
    const wsUrl = opts.wsUrl || null;
    const mp4Url = opts.mp4Url || null;
    const onMode = opts.onMode || null;
    const mseTimeoutMs = opts.mseTimeoutMs || 3000;
    const webrtcTimeoutMs = opts.webrtcTimeoutMs || 1500;
    const tryMseOnNoWebRtc = opts.tryMseOnNoWebRtc !== false;

    let stopped = false;
    let ws = null;
    let pc = null;
    let ms = null;
    let sb = null;
    let objUrl = null;
    let fallbackTimer = 0;

    const cleanupTransport = () => {
      clearTimeout(fallbackTimer);
      if (pc) {
        try {
          pc.oniceconnectionstatechange = null;
          pc.onicecandidate = null;
          pc.ontrack = null;
          pc.close();
        } catch {}
        pc = null;
      }
      if (ws) {
        try {
          ws.onclose = ws.onerror = ws.onmessage = null;
          ws.close();
        } catch {}
        ws = null;
      }
      if (objUrl) {
        URL.revokeObjectURL(objUrl);
        objUrl = null;
      }
      ms = null;
      sb = null;
    };

    activePlayers.set(videoEl, {
      stop() {
        stopped = true;
        cleanupTransport();
      },
    });

    const fallbackMp4 = () => {
      if (stopped || !mp4Url) return;
      cleanupTransport();
      if (onMode) onMode("MP4");
      videoEl.srcObject = null;
      videoEl.src = mp4Url;
      videoEl.play().catch(() => {});
    };

    const startMse = () => {
      if (stopped || !wsUrl) return fallbackMp4();
      cleanupTransport();
      const MS = global.ManagedMediaSource || global.MediaSource;
      if (!MS) return fallbackMp4();

      if (onMode) onMode("MSE");
      ms = new MS();
      objUrl = URL.createObjectURL(ms);
      videoEl.srcObject = null;
      videoEl.src = objUrl;

      const queue = [];
      let lastPrune = 0;
      const flush = () => {
        if (stopped || !sb || sb.updating) return;
        const now = performance.now();
        if (now - lastPrune > 15000 && videoEl.buffered.length) {
          const start = videoEl.buffered.start(0);
          const end = videoEl.buffered.end(videoEl.buffered.length - 1);
          if (end - start > 35) {
            lastPrune = now;
            try {
              sb.remove(start, end - 15);
              return;
            } catch {}
          }
        }
        if (!queue.length) return;
        try {
          sb.appendBuffer(queue.shift());
        } catch {
          queue.length = 0;
        }
        if (videoEl.buffered.length) {
          const end = videoEl.buffered.end(videoEl.buffered.length - 1);
          if (end - videoEl.currentTime > 0.8) videoEl.currentTime = end - 0.1;
        }
      };

      ms.addEventListener(
        "sourceopen",
        () => {
          if (stopped) return;
          ws = new WebSocket(wsUrl);
          ws.binaryType = "arraybuffer";
          ws.onopen = () => {
            const codecs = [
              'video/mp4; codecs="avc1.640032"',
              'video/mp4; codecs="avc1.640029"',
              'video/mp4; codecs="avc1.64001F"',
              'video/mp4; codecs="avc1.42E01E"',
              'audio/mp4; codecs="mp4a.40.2"',
            ]
              .filter((c) => MS.isTypeSupported(c))
              .join(",");
            ws.send(JSON.stringify({ type: "mse", value: codecs }));
          };
          ws.onmessage = (ev) => {
            if (stopped) return;
            if (typeof ev.data === "string") {
              let msg;
              try {
                msg = JSON.parse(ev.data);
              } catch {
                return;
              }
              if (msg.type === "mse" && msg.value && !sb) {
                try {
                  sb = ms.addSourceBuffer(msg.value);
                  sb.mode = "segments";
                  sb.addEventListener("updateend", flush);
                } catch {
                  fallbackMp4();
                }
              }
            } else if (sb) {
              queue.push(ev.data);
              if (queue.length > 30) queue.splice(0, queue.length - 10);
              flush();
              if (videoEl.paused) videoEl.play().catch(() => {});
            }
          };
          ws.onerror = fallbackMp4;
        },
        { once: true },
      );

      fallbackTimer = setTimeout(() => {
        if (!stopped && videoEl.readyState < 2) fallbackMp4();
      }, mseTimeoutMs);
    };

    if (!wsUrl || !global.RTCPeerConnection) {
      return tryMseOnNoWebRtc ? startMse() : fallbackMp4();
    }

    try {
      if (onMode) onMode("WEBRTC");
      pc = new RTCPeerConnection({ iceServers: [] });
      const remote = new MediaStream();
      videoEl.srcObject = remote;

      pc.ontrack = (ev) => {
        if (stopped) return;
        remote.addTrack(ev.track);
        videoEl.play().catch(() => {});
      };

      pc.addTransceiver("video", { direction: "recvonly" });
      pc.addTransceiver("audio", { direction: "recvonly" });

      ws = new WebSocket(wsUrl);
      ws.onopen = async () => {
        if (stopped || !pc) return;
        try {
          const offer = await pc.createOffer();
          await pc.setLocalDescription(offer);
          ws.send(JSON.stringify({ type: "webrtc/offer", value: offer.sdp }));
        } catch {
          startMse();
        }
      };
      pc.onicecandidate = (ev) => {
        if (stopped || !ws || ws.readyState !== 1) return;
        ws.send(
          JSON.stringify({
            type: "webrtc/candidate",
            value: ev.candidate ? ev.candidate.candidate : "",
          }),
        );
      };
      ws.onmessage = async (ev) => {
        if (stopped || !pc || typeof ev.data !== "string") return;
        let msg;
        try {
          msg = JSON.parse(ev.data);
        } catch {
          return;
        }
        try {
          if (msg.type === "webrtc/answer") {
            await pc.setRemoteDescription({ type: "answer", sdp: msg.value });
          } else if (msg.type === "webrtc/candidate" && msg.value) {
            await pc.addIceCandidate({ candidate: msg.value, sdpMid: "0" });
          } else if (msg.type === "error") {
            startMse();
          }
        } catch {}
      };
      ws.onerror = startMse;
      const onConnChange = () => {
        if (
          !stopped &&
          pc &&
          (pc.iceConnectionState === "failed" ||
            pc.iceConnectionState === "disconnected" ||
            pc.connectionState === "failed")
        ) {
          startMse();
        }
      };
      pc.oniceconnectionstatechange = onConnChange;
      pc.onconnectionstatechange = onConnChange;

      fallbackTimer = setTimeout(() => {
        if (!stopped && videoEl.readyState < 2) startMse();
      }, webrtcTimeoutMs);
    } catch {
      startMse();
    }
  }

  global.HobPlayer = { start, stop };
})(window);
