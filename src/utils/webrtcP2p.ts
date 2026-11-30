import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { api } from "../api";

const ICE_SERVERS: RTCIceServer[] = [
  { urls: "stun:stun.l.google.com:19302" },
  { urls: "stun:stun1.l.google.com:19302" },
  { urls: "stun:stun.cloudflare.com:3478" },
];

let activePc: RTCPeerConnection | null = null;
let activeDc: RTCDataChannel | null = null;
let sessionToken = 0;
let rxQueue: Promise<void> = Promise.resolve();
let txListenerUnlisten: UnlistenFn | null = null;

function waitForIceGathering(
  pc: RTCPeerConnection,
  token: number,
  timeoutMs = 3800
): Promise<void> {
  if (pc.iceGatheringState === "complete") {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let settled = false;
    let candidateTimer: number | null = null;

    const finish = () => {
      if (settled) return;
      settled = true;
      pc.removeEventListener("icegatheringstatechange", onState);
      pc.removeEventListener("icecandidate", onCand);
      window.clearTimeout(hardTimer);
      if (candidateTimer !== null) window.clearTimeout(candidateTimer);
      resolve();
    };

    const onState = () => {
      if (sessionToken !== token || pc.iceGatheringState === "complete") {
        finish();
      }
    };

    const onCand = (ev: RTCPeerConnectionIceEvent) => {
      if (sessionToken !== token) {
        finish();
        return;
      }
      if (!ev.candidate) {
        finish();
      } else if (candidateTimer === null) {
        // Once we have candidates, wait briefly for remaining reflexive ones
        candidateTimer = window.setTimeout(finish, 1200);
      }
    };

    const hardTimer = window.setTimeout(finish, timeoutMs);
    pc.addEventListener("icegatheringstatechange", onState);
    pc.addEventListener("icecandidate", onCand);
  });
}

export function stopWebrtcTransport(): void {
  sessionToken += 1;
  rxQueue = Promise.resolve();
  if (activeDc) {
    try {
      activeDc.onopen = null;
      activeDc.onmessage = null;
      activeDc.onclose = null;
      activeDc.onerror = null;
      activeDc.close();
    } catch {
      // ignore close errors
    }
    activeDc = null;
  }
  if (activePc) {
    try {
      activePc.ondatachannel = null;
      activePc.onconnectionstatechange = null;
      activePc.close();
    } catch {
      // ignore close errors
    }
    activePc = null;
  }
}

export async function initWebrtcTxListener(): Promise<UnlistenFn> {
  if (txListenerUnlisten) {
    return txListenerUnlisten;
  }
  const unlisten = await listen<number[]>("p2p-webrtc-tx", async (ev) => {
    const dc = activeDc;
    if (!dc || dc.readyState !== "open") return;
    // Gentle backpressure if SCTP send buffer fills up during huge file transfers
    while (dc.readyState === "open" && dc.bufferedAmount > 1024 * 1024) {
      await new Promise((r) => setTimeout(r, 20));
    }
    if (dc.readyState === "open") {
      try {
        dc.send(new Uint8Array(ev.payload));
      } catch {
        // Ignore transient send failure; onclose/onerror handles teardown
      }
    }
  });
  txListenerUnlisten = unlisten;
  return unlisten;
}

function wireDataChannel(
  pc: RTCPeerConnection,
  dc: RTCDataChannel,
  iAmHost: boolean,
  roomCode: string,
  token: number
): void {
  activeDc = dc;
  dc.binaryType = "arraybuffer";

  dc.onopen = async () => {
    if (sessionToken !== token) return;
    try {
      const helloBytes = await api.p2pWebrtcChannelOpen(iAmHost, roomCode);
      if (sessionToken === token && dc.readyState === "open") {
        dc.send(new Uint8Array(helloBytes));
      }
    } catch (e) {
      if (sessionToken === token) {
        await api.p2pWebrtcSetError(String(e));
      }
    }
  };

  dc.onmessage = (ev) => {
    if (sessionToken !== token) return;
    rxQueue = rxQueue.then(async () => {
      if (sessionToken !== token) return;
      try {
        let bytes: number[];
        if (ev.data instanceof ArrayBuffer) {
          bytes = Array.from(new Uint8Array(ev.data));
        } else if (ev.data instanceof Blob) {
          const buf = await ev.data.arrayBuffer();
          bytes = Array.from(new Uint8Array(buf));
        } else {
          return;
        }
        await api.p2pWebrtcRecvPacket(bytes);
      } catch (err) {
        if (sessionToken === token) {
          await api.p2pWebrtcSetError(String(err));
          stopWebrtcTransport();
        }
      }
    });
  };

  dc.onclose = () => {
    if (sessionToken !== token) return;
    stopWebrtcTransport();
    void api.p2pWebrtcClosed();
  };

  dc.onerror = () => {
    if (sessionToken !== token) return;
    void api.p2pWebrtcSetError(
      "Conexão WebRTC P2P interrompida. Verifique a internet ou use a aba Rede Local / VPN."
    );
    stopWebrtcTransport();
  };

  pc.onconnectionstatechange = () => {
    if (sessionToken !== token) return;
    if (pc.connectionState === "failed") {
      void api.p2pWebrtcSetError(
        "Não foi possível estabelecer túnel direto pela internet (NAT restrito). Tente novamente ou use a aba Rede Local / VPN."
      );
      stopWebrtcTransport();
    }
  };
}

export async function startOnlineHostRoom(deviceName?: string): Promise<void> {
  stopWebrtcTransport();
  const token = sessionToken;
  await initWebrtcTxListener();

  const snap = await api.p2pStartOnlineHost(deviceName);
  if (sessionToken !== token) return;
  const roomCode = snap.pairing_code;

  const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
  activePc = pc;
  const dc = pc.createDataChannel("lockpad-p2p", { ordered: true });
  wireDataChannel(pc, dc, true, roomCode, token);

  const offer = await pc.createOffer();
  if (sessionToken !== token) return;
  await pc.setLocalDescription(offer);
  await waitForIceGathering(pc, token);
  if (sessionToken !== token || !pc.localDescription) return;

  await api.p2pSignalPost(
    roomCode,
    "host-offer",
    JSON.stringify(pc.localDescription)
  );

  const seenIds: string[] = [];
  // Poll silently in background while room is still waiting for guest answer
  const pollLoop = async () => {
    while (sessionToken === token) {
      if (dc.readyState === "open" || pc.connectionState === "connected") {
        return;
      }
      try {
        const res = await api.p2pSignalPoll(roomCode, "guest-answer", seenIds);
        if (sessionToken !== token) return;
        if (res) {
          seenIds.push(res.id);
          const ans = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
          if (!pc.currentRemoteDescription) {
            await pc.setRemoteDescription(ans);
          }
        }
      } catch {
        // Transient network hiccup; keep polling while room stays open
      }
      await new Promise((r) => setTimeout(r, 1500));
    }
  };
  void pollLoop();
}

export async function joinOnlineRoom(
  roomCode: string,
  deviceName?: string
): Promise<void> {
  stopWebrtcTransport();
  const token = sessionToken;
  await initWebrtcTxListener();

  const cleanCode = roomCode.trim().toUpperCase();
  await api.p2pStartOnlineConnect(cleanCode, deviceName);
  if (sessionToken !== token) return;

  const seenIds: string[] = [];
  let offerDesc: RTCSessionDescriptionInit | null = null;
  const deadline = Date.now() + 35000;

  while (sessionToken === token && Date.now() < deadline) {
    try {
      const res = await api.p2pSignalPoll(cleanCode, "host-offer", seenIds);
      if (sessionToken !== token) return;
      if (res) {
        seenIds.push(res.id);
        offerDesc = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
        break;
      }
    } catch (err) {
      if (sessionToken !== token) return;
      await api.p2pWebrtcSetError(String(err));
      return;
    }
    await new Promise((r) => setTimeout(r, 1200));
  }

  if (sessionToken !== token) return;
  if (!offerDesc) {
    await api.p2pWebrtcSetError(
      "Sala não encontrada ou expirada. Peça ao computador anfitrião para abrir uma nova Sala Online."
    );
    return;
  }

  const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
  activePc = pc;
  pc.ondatachannel = (ev) => {
    if (sessionToken !== token) return;
    wireDataChannel(pc, ev.channel, false, cleanCode, token);
  };

  try {
    await pc.setRemoteDescription(offerDesc);
    if (sessionToken !== token) return;

    const answer = await pc.createAnswer();
    if (sessionToken !== token) return;
    await pc.setLocalDescription(answer);
    await waitForIceGathering(pc, token);
    if (sessionToken !== token || !pc.localDescription) return;

    await api.p2pSignalPost(
      cleanCode,
      "guest-answer",
      JSON.stringify(pc.localDescription)
    );
  } catch (err) {
    if (sessionToken === token) {
      await api.p2pWebrtcSetError(String(err));
      stopWebrtcTransport();
    }
  }
}
