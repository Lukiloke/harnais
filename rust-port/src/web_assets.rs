//! The single page served by `harnais --web`.
//!
//! One document, no build step and no external asset: the glass panels, the
//! queue and the marketplace drawer all live here. The page polls
//! `/api/state` and posts small JSON actions.

pub const PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>harnais</title>
<style>
:root{
  --bg1:#070b18; --bg2:#101a33; --accent:#67e8f9; --accent2:#a78bfa;
  --text:#e6eeff; --muted:#8b9bbd; --glass:rgba(255,255,255,.06);
  --glass2:rgba(255,255,255,.09); --stroke:rgba(255,255,255,.14);
  --danger:#ff788c; --ok:#78f0b4; --warn:#f0c674; --on-accent:#08111f; --radius:22px;
  --code:rgba(0,0,0,.30); --shadow:rgba(0,0,0,.28); --shadow-soft:rgba(0,0,0,.12);
  --inset:rgba(255,255,255,.08);
}
body[data-theme="atelier"]{
  --bg1:#f4efe6; --bg2:#e7dcc8; --accent:#aa5239; --accent2:#6a704a;
  --text:#2d2822; --muted:#7d7264; --glass:rgba(255,255,255,.55);
  --glass2:rgba(255,255,255,.72); --stroke:rgba(45,40,34,.14);
  --danger:#96322d; --ok:#507846; --warn:#9a6b12; --on-accent:#fff8ee;
  --code:rgba(45,40,34,.08); --shadow:rgba(45,40,34,.14); --shadow-soft:rgba(45,40,34,.10);
  --inset:rgba(255,255,255,.55);
}
body[data-theme="flux"]{
  --bg1:#050705; --bg2:#0b140b; --accent:#aaff50; --accent2:#5af0aa;
  --text:#d8ffd0; --muted:#64785f; --glass:rgba(120,255,120,.05);
  --glass2:rgba(120,255,120,.09); --stroke:rgba(120,255,120,.18);
  --danger:#ff5a5a; --ok:#5af0aa; --warn:#d8f06a;
  --code:rgba(0,0,0,.34); --shadow:rgba(0,0,0,.35); --shadow-soft:rgba(0,0,0,.18);
  --inset:rgba(170,255,80,.08);
}
*{box-sizing:border-box}
html,body{height:100%;overflow-x:clip}
body{
  margin:0; color:var(--text); font:15px/1.55 ui-sans-serif,system-ui,"Segoe UI",Inter,sans-serif;
  background:
    radial-gradient(1100px 700px at 12% -10%, color-mix(in srgb, var(--accent) 22%, transparent), transparent 60%),
    radial-gradient(900px 600px at 95% 0%, color-mix(in srgb, var(--accent2) 20%, transparent), transparent 55%),
    linear-gradient(160deg, var(--bg1), var(--bg2));
  background-attachment:fixed;
}
/* Scrollbars: thin, themed, and quiet until hovered. */
*{scrollbar-width:thin;scrollbar-color:color-mix(in srgb,var(--muted) 42%,transparent) transparent}
*::-webkit-scrollbar{width:10px;height:10px}
*::-webkit-scrollbar-track{background:transparent}
*::-webkit-scrollbar-thumb{background:color-mix(in srgb,var(--muted) 32%,transparent);border:3px solid transparent;background-clip:content-box;border-radius:999px}
*::-webkit-scrollbar-thumb:hover{background:color-mix(in srgb,var(--accent) 55%,transparent);background-clip:content-box}
button:focus-visible,input:focus-visible,textarea:focus-visible,[role="button"]:focus-visible{outline:2px solid color-mix(in srgb,var(--accent) 70%,transparent);outline-offset:2px}
.app{max-width:1440px;margin:0 auto;padding:22px;display:flex;flex-direction:column;gap:16px;height:100vh;overflow-x:clip}
.glass{
  background:var(--glass); border:1px solid var(--stroke); border-radius:var(--radius);
  backdrop-filter:blur(18px) saturate(140%); -webkit-backdrop-filter:blur(18px) saturate(140%);
  box-shadow:0 18px 50px var(--shadow), inset 0 1px 0 var(--inset);
}
.bar{position:relative;z-index:60;display:flex;align-items:center;justify-content:space-between;gap:14px;padding:12px 18px}
.brand{display:flex;align-items:center;gap:11px;font-weight:650;font-size:15.5px;letter-spacing:.2px}
.dot{width:11px;height:11px;border-radius:50%;background:var(--accent);box-shadow:0 0 0 4px color-mix(in srgb,var(--accent) 14%,transparent),0 0 18px var(--accent)}
.tag{font-size:10px;text-transform:uppercase;letter-spacing:.16em;color:var(--muted);padding:3px 7px;border-radius:999px;border:1px solid var(--stroke);background:var(--glass2)}
.chips{display:flex;align-items:center;gap:8px;flex-wrap:wrap;justify-content:flex-end}
.chip{font-size:12px;padding:6px 11px;border-radius:999px;border:1px solid var(--stroke);background:var(--glass2);color:var(--text)}
.chip.muted{color:var(--muted);max-width:280px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
button.chip{cursor:pointer;transition:border-color .15s ease,background .15s ease,transform .1s ease}
button.chip:hover{border-color:color-mix(in srgb,var(--accent) 60%,var(--stroke))}
button.chip:active{transform:translateY(1px)}
.theme-picker,.pick{position:relative;display:inline-flex}
.theme-btn,.pick-btn{display:flex;align-items:center;gap:7px;padding:6px 11px;cursor:pointer}
.pick-btn{justify-content:space-between;min-width:96px}
.pick-label{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.theme-btn .caret,.pick-btn .caret{font-size:9px;color:var(--muted);margin-left:2px;transition:transform .15s ease}
button[aria-expanded="true"] .caret{transform:rotate(180deg)}
.swatch{width:12px;height:12px;border-radius:50%;border:1px solid var(--stroke);display:inline-block;flex:none}
.swatch.orbit{background:linear-gradient(135deg,#67e8f9,#a78bfa)}
.swatch.atelier{background:linear-gradient(135deg,#aa5239,#6a704a)}
.swatch.flux{background:linear-gradient(135deg,#aaff50,#5af0aa)}
.chip.input{font:inherit;font-size:12px;color:var(--text);background:var(--glass2);border:1px solid var(--stroke);border-radius:999px;padding:6px 10px;min-width:0}
#model-input{width:150px}
.native-pick{display:none}
.chip.input:focus{outline:none;border-color:var(--accent);box-shadow:0 0 0 3px color-mix(in srgb,var(--accent) 18%,transparent)}
.theme-menu,.pick-menu{position:absolute;right:0;top:calc(100% + 8px);z-index:50;width:236px;padding:6px;border-radius:16px;background:color-mix(in srgb,var(--bg2) 96%,transparent);border:1px solid var(--stroke);backdrop-filter:blur(20px);box-shadow:0 20px 50px var(--shadow);display:flex;flex-direction:column;gap:2px;max-height:calc(100dvh - 96px);overflow-y:auto;animation:pop .12s ease-out}
@keyframes pop{from{opacity:0;transform:translateY(-4px)}to{opacity:1;transform:none}}
@keyframes pop-up{from{opacity:0;transform:translateY(4px)}to{opacity:1;transform:none}}
.theme-menu.up,.pick-menu.up{top:auto;bottom:calc(100% + 8px);animation:pop-up .12s ease-out}
.theme-menu[hidden],.pick-menu[hidden]{display:none}
.pick-menu{width:252px}
.theme-option,.pick-option{display:flex;align-items:center;gap:10px;width:100%;padding:8px 10px;border:0;border-radius:11px;background:transparent;color:var(--text);font:inherit;text-align:left;cursor:pointer;outline:none}
.theme-option:hover,.theme-option[aria-selected="true"],.pick-option:hover,.pick-option[aria-selected="true"],.pick-option:focus-visible{background:color-mix(in srgb,var(--accent) 14%,transparent)}
.pick-option:focus-visible{box-shadow:inset 0 0 0 1px color-mix(in srgb,var(--accent) 55%,transparent)}
.theme-option b,.pick-option b{display:block;font-size:13px;font-weight:650}
.theme-option small,.pick-option small{display:block;color:var(--muted);font-size:11px}
.theme-option .check,.pick-option .check{margin-left:auto;color:var(--accent);opacity:0;font-size:12px}
.theme-option[aria-selected="true"] .check,.pick-option[aria-selected="true"] .check{opacity:1}
main{display:grid;grid-template-columns:minmax(0,1fr) 344px;gap:16px;min-height:0;flex:1}
.chat{display:flex;flex-direction:column;min-height:0;overflow:hidden}
.messages{padding:22px 22px 8px;overflow-y:auto;display:flex;flex-direction:column;gap:14px;flex:1;scroll-behavior:smooth}
.messages[hidden]{display:none}
.welcome{flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;padding:34px 26px;gap:12px}
.welcome[hidden]{display:none}
.kicker{font-size:10.5px;letter-spacing:.22em;text-transform:uppercase;color:var(--muted);padding:5px 11px;border-radius:999px;border:1px solid var(--stroke);background:var(--glass2)}
.welcome h1{margin:0;font-size:clamp(28px,4vw,44px);line-height:1.1;letter-spacing:-.025em;background:linear-gradient(120deg,var(--text),var(--accent) 55%,var(--accent2));-webkit-background-clip:text;background-clip:text;color:transparent}
.welcome p{margin:0;max-width:48ch;color:var(--muted);font-size:13.5px}
.suggestions{display:flex;gap:8px;flex-wrap:wrap;justify-content:center;margin-top:16px}
.suggestions button{border:1px solid var(--stroke);background:var(--glass2);color:var(--text);border-radius:999px;padding:9px 15px;font:inherit;font-size:12.5px;cursor:pointer;transition:border-color .15s ease,transform .15s ease,box-shadow .15s ease}
.suggestions button:hover{border-color:var(--accent);transform:translateY(-1px);box-shadow:0 8px 22px var(--shadow-soft)}
.msg{max-width:88%;padding:12px 15px;border-radius:18px;border:1px solid var(--stroke);white-space:pre-wrap;word-break:break-word;box-shadow:0 6px 18px var(--shadow-soft)}
.msg.user{align-self:flex-end;background:linear-gradient(135deg,color-mix(in srgb,var(--accent) 22%,var(--glass2)),color-mix(in srgb,var(--accent) 9%,var(--glass2)));border-color:color-mix(in srgb,var(--accent) 30%,var(--stroke));border-bottom-right-radius:6px}
.msg.assistant{align-self:flex-start;background:var(--glass2);border-bottom-left-radius:6px}
.msg.tool{align-self:stretch;max-width:100%;font:12.5px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace;color:var(--muted);background:color-mix(in srgb, var(--accent2) 7%, transparent);border-left:2px solid color-mix(in srgb,var(--accent2) 45%,transparent);box-shadow:none}
.msg .who{display:block;font:600 10px/1 ui-sans-serif;letter-spacing:.14em;text-transform:uppercase;color:var(--muted);margin-bottom:6px}
.msg strong{font-weight:650;color:var(--text)}
.msg em{font-style:italic}
.msg code{padding:1px 5px;border-radius:6px;background:var(--code);font:12.5px/1.5 ui-monospace,Consolas,monospace}
.msg pre{margin:8px 0;padding:10px 12px;border-radius:10px;background:var(--code);overflow-x:auto;font:12.5px/1.5 ui-monospace,Consolas,monospace;white-space:pre-wrap}
.msg h3,.msg h4{margin:8px 0 4px;font-size:14px}
.stream{padding:0 18px 8px;display:flex}
.stream:empty{display:none}
.stream .msg{max-width:88%}
.stream .cursor{display:inline-block;width:8px;height:16px;background:var(--accent);vertical-align:-2px;animation:blink 1s steps(2) infinite}
@keyframes blink{50%{opacity:0}}
.reasoning{padding:0 18px 8px;color:var(--muted);font-style:italic;font-size:13px;white-space:pre-wrap}
.queue{display:flex;flex-direction:column;gap:8px;padding:0 18px 10px;max-height:40vh;overflow-y:auto;flex-shrink:0}
.qcard{display:flex;gap:10px;align-items:flex-start;padding:9px 11px;border-radius:14px;border:1px dashed var(--stroke);background:color-mix(in srgb, var(--accent) 6%, transparent)}
.qcard .text{flex:1;white-space:pre-wrap;word-break:break-word;font-size:13.5px}
.qcard .acts{display:flex;gap:4px}
.icon{border:1px solid var(--stroke);background:var(--glass2);color:var(--text);border-radius:9px;width:26px;height:26px;cursor:pointer;line-height:1}
.icon:hover{border-color:var(--accent)}
.qcard textarea{flex:1;min-width:0;width:100%;min-height:52px;resize:vertical;border-radius:10px;border:1px solid var(--stroke);background:var(--glass2);color:var(--text);padding:7px 9px;font:inherit}
.composer{padding:14px 16px 16px;border-top:1px solid var(--stroke);display:flex;flex-direction:column;gap:9px;background:linear-gradient(180deg,transparent,color-mix(in srgb,var(--bg1) 22%,transparent))}
.composer textarea{
  width:100%;min-height:56px;max-height:220px;resize:none;padding:13px 15px;border-radius:16px;
  border:1px solid var(--stroke);background:color-mix(in srgb,var(--bg1) 30%,var(--glass2));color:var(--text);font:inherit;line-height:1.5;outline:none;transition:border-color .15s ease,box-shadow .15s ease;
}
.composer textarea::placeholder{color:color-mix(in srgb,var(--muted) 75%,transparent)}
.composer textarea:focus{border-color:var(--accent);box-shadow:0 0 0 3px color-mix(in srgb, var(--accent) 16%, transparent)}
.composer-actions{display:flex;align-items:center;gap:10px}
.hint{flex:1;color:var(--muted);font-size:11.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.btn{border-radius:12px;border:1px solid var(--stroke);background:var(--glass2);color:var(--text);padding:9px 16px;cursor:pointer;font:inherit;font-size:13.5px;transition:border-color .15s ease,box-shadow .15s ease,transform .1s ease,opacity .15s ease}
.btn:hover{border-color:color-mix(in srgb,var(--accent) 65%,var(--stroke))}
.btn:active{transform:translateY(1px)}
.btn.primary{background:linear-gradient(135deg,var(--accent),var(--accent2));color:var(--on-accent);border:none;font-weight:650;box-shadow:0 10px 24px color-mix(in srgb,var(--accent) 22%,transparent)}
.btn.primary:hover{box-shadow:0 12px 30px color-mix(in srgb,var(--accent) 32%,transparent)}
.btn.ghost{color:var(--text);opacity:.82}
.btn.ghost:hover{opacity:1;background:var(--glass)}
#compact-btn,#new-session{width:100%;margin:8px 0 4px;text-align:center}
#new-session{border-style:dashed;color:var(--muted);margin-bottom:10px}
#new-session:hover{color:var(--text)}
.side{display:flex;flex-direction:column;gap:16px;min-height:0;overflow-y:auto;min-width:0;padding-right:2px}
/* A panel keeps its content height; the side scrolls instead of clipping it. */
.side .panel{flex:0 0 auto}
.panel{padding:16px 18px;overflow:hidden;display:flex;flex-direction:column;min-height:0}
.panel h2{display:flex;align-items:center;gap:8px;margin:0 0 12px;font:600 10.5px/1 ui-sans-serif;letter-spacing:.16em;text-transform:uppercase;color:var(--muted)}
.panel h2::before{content:"";width:5px;height:5px;border-radius:50%;background:var(--accent);opacity:.85}
.panel .row{display:flex;align-items:baseline;justify-content:space-between;gap:10px;font-size:13px;padding:6px 0;border-bottom:1px solid color-mix(in srgb,var(--stroke) 45%,transparent)}
.panel .row:last-of-type{border-bottom:0}
.panel .row span:first-child{font-size:10.5px;letter-spacing:.1em;text-transform:uppercase;color:var(--muted);flex:none}
.panel .row span:last-child{color:var(--text);text-align:right;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:64%;font-variant-numeric:tabular-nums}
.panel .item{font-size:12.5px;color:var(--muted);padding:4px 0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.panel .item.session{padding:7px 10px;margin:2px 0;border-radius:10px;border:1px solid transparent;color:var(--text);cursor:pointer;transition:background .15s ease,border-color .15s ease,transform .1s ease}
.panel .item.session:hover{background:var(--glass2);border-color:var(--stroke);transform:translateX(2px)}
.panel .item.session::after{content:"→";float:right;margin-left:8px;color:var(--accent);opacity:0;transition:opacity .15s ease}
.panel .item.session:hover::after{opacity:1}
.panel .item.skill-name::before{content:"◇";margin-right:7px;color:color-mix(in srgb,var(--accent2) 70%,var(--muted));font-size:10px}
#activity{flex:1;min-height:0;overflow-y:auto}
#notice{overflow-y:auto}
#activity .item{font:12px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace;color:color-mix(in srgb,var(--text) 82%,var(--muted));border-bottom:1px solid color-mix(in srgb,var(--stroke) 35%,transparent);overflow-wrap:anywhere;white-space:normal}
#activity .item:last-child{border-bottom:0}
.panel .list{max-height:230px;overflow-y:auto;padding-right:2px;margin-top:2px}
#skills .list{max-height:150px}
.panel .empty{color:var(--muted);font-size:12.5px;font-style:italic}
.overlay{position:fixed;inset:0;background:rgba(3,6,14,.55);backdrop-filter:blur(6px);display:grid;place-items:center;z-index:80}
.overlay[hidden],.drawer[hidden]{display:none}
/* A long command must scroll inside the box, not push the buttons off screen. */
.modal{width:min(580px,92vw);max-height:calc(100dvh - 24px);display:flex;flex-direction:column;padding:22px;border-radius:24px;background:color-mix(in srgb,var(--bg2) 92%,transparent);border:1px solid var(--stroke);box-shadow:0 30px 80px var(--shadow),inset 0 1px 0 var(--inset)}
.modal h3{margin:0;font-size:16px;flex-shrink:0;letter-spacing:-.01em}
.modal-head{display:flex;align-items:flex-start;gap:12px;margin-bottom:14px;flex-shrink:0}
.modal-icon{width:36px;height:36px;flex:none;display:grid;place-items:center;border-radius:12px;font:700 15px/1 ui-sans-serif;color:var(--danger);background:color-mix(in srgb,var(--danger) 14%,transparent);border:1px solid color-mix(in srgb,var(--danger) 38%,transparent)}
.modal-head p{margin:3px 0 0;font-size:12.5px;color:var(--muted)}
.modal-diff-label{margin:0 0 6px;font-size:11px;letter-spacing:.02em;color:var(--muted);flex-shrink:0}
.modal pre{margin:0 0 12px;padding:13px 14px;border-radius:14px;border:1px solid var(--stroke);background:color-mix(in srgb,var(--bg1) 55%,transparent);white-space:pre-wrap;word-break:break-word;font:12.5px/1.6 ui-monospace,SFMono-Regular,Consolas,monospace;min-height:0;overflow-y:auto;flex-shrink:1}
.modal-hint{margin:0 0 14px;font-size:11px;letter-spacing:.02em;color:var(--muted);text-align:right;flex-shrink:0}
.modal .actions{display:flex;gap:10px;justify-content:flex-end;flex-shrink:0}
.modal .actions .btn{padding:10px 18px}
.btn.danger{color:var(--danger);border-color:color-mix(in srgb,var(--danger) 35%,var(--stroke))}
.btn.danger:hover{background:color-mix(in srgb,var(--danger) 10%,transparent);border-color:var(--danger)}
.modal .actions .btn.ghost{color:var(--text)}
#confirm{z-index:90}
/* Above the top bar, or its header and close button disappear under it. */
.drawer{position:fixed;top:0;right:0;height:100%;width:min(520px,96vw);z-index:70;padding:18px;overflow-y:auto;background:var(--glass2);border-left:1px solid var(--stroke);backdrop-filter:blur(24px);box-shadow:-30px 0 80px var(--shadow)}
.drawer h2{margin:0 0 4px;font-size:18px}
.drawer-head{display:flex;align-items:center;justify-content:space-between;gap:10px}
.drawer-head .icon{width:34px;height:34px;font-size:16px}
.drawer p.sub{margin:0 0 16px;color:var(--muted);font-size:12.5px}
.browse{display:flex;gap:8px;margin:12px 0 6px}
.browse input{flex:1;min-width:0;padding:9px 11px;border-radius:11px;border:1px solid var(--stroke);background:var(--glass2);color:var(--text);font:inherit;outline:none}
.browse input:focus{border-color:var(--accent);box-shadow:0 0 0 3px color-mix(in srgb,var(--accent) 16%,transparent)}
.skill{border:1px solid var(--stroke);border-radius:16px;padding:12px 14px;margin-bottom:10px;background:var(--glass)}
.skill .top{display:flex;justify-content:space-between;gap:10px;align-items:center}
.skill .name{font-weight:650}
.skill .desc{color:var(--muted);font-size:12.5px;margin:4px 0 8px}
.skill .meta{font-size:11.5px;color:var(--muted);margin-bottom:8px}
.skill .acts{display:flex;gap:6px;flex-wrap:wrap}
.badge{font-size:10.5px;letter-spacing:.08em;text-transform:uppercase;padding:3px 8px;border-radius:999px;border:1px solid var(--stroke)}
.badge.clean{color:var(--ok);border-color:color-mix(in srgb,var(--ok) 50%,transparent)}
.badge.info{color:var(--muted)}
.badge.review{color:var(--warn);border-color:color-mix(in srgb,var(--warn) 45%,transparent)}
.badge.dangerous{color:var(--danger);border-color:color-mix(in srgb,var(--danger) 60%,transparent)}
.findings{margin:8px 0 0;padding-left:16px;font-size:12px;color:var(--muted)}
.findings li{margin:2px 0}
.notice{font-size:12px;color:var(--text);padding:7px 10px;margin-bottom:6px;border-radius:10px;border:1px solid var(--stroke);background:color-mix(in srgb,var(--accent2) 8%,transparent);overflow-wrap:anywhere}
.notice:last-child{margin-bottom:0}

/* A small status dot in front of the permission mode: amber asks, green is
   read-only, red never asks. The label itself stays readable in every theme. */
#permissions-btn .pick-label::before{content:"";display:inline-block;width:7px;height:7px;border-radius:50%;margin-right:7px;vertical-align:1px;background:var(--muted)}
body[data-permissions="allow"] #permissions-btn .pick-label::before{background:var(--warn)}
body[data-permissions="excluded"] #permissions-btn .pick-label::before{background:var(--ok)}
body[data-permissions="override"] #permissions-btn .pick-label::before{background:var(--danger)}
@media (prefers-reduced-motion:reduce){*{animation:none!important;transition:none!important;scroll-behavior:auto!important}}
/* Narrow windows: the chat keeps the top, and the side panels become one
   horizontal, snapping strip under it. Hiding them would make sessions and
   skills unreachable without a mouse. */
@media (max-width:900px){
  body{overflow:hidden}
  .app{height:100dvh;min-height:0;padding:8px;gap:8px}
  .bar{flex-wrap:wrap;padding:8px 10px;gap:8px}
  .brand{font-size:14px}
  .brand .tag{padding:2px 6px}
  .chips{flex:1;min-width:0;gap:6px;justify-content:flex-end}
  .chip{padding:6px 9px;font-size:11.5px}
  .chip.muted{display:none}
  .pick-btn{min-width:0;max-width:132px;padding:6px 9px}
  #model-input{width:106px}
  main{grid-template-columns:1fr;grid-template-rows:minmax(0,1fr) clamp(178px,30vh,240px);gap:8px;min-height:0}
  .chat{min-height:0}
  .messages{padding:12px 12px 4px;gap:10px}
  .msg{max-width:94%;padding:10px 12px}
  .stream{padding:0 12px 6px}
  .reasoning{padding:0 12px 6px}
  .queue{padding:0 12px 8px;gap:6px}
  .qcard{padding:8px 9px}
  .qcard .acts{gap:6px}
  .icon{width:34px;height:34px;font-size:15px;border-radius:10px}
  .composer{padding:8px 10px 10px;gap:6px}
  .composer textarea{min-height:44px;padding:10px 12px}
  .hint{font-size:11px}
  .welcome{padding:10px 12px;gap:8px}
  .kicker{font-size:9.5px;padding:4px 9px}
  .welcome h1{font-size:clamp(22px,5vw,28px)}
  .welcome p{font-size:12.5px}
  .suggestions{gap:6px;margin-top:8px}
  .suggestions button{padding:8px 12px;font-size:12px}
  .side{display:flex;flex-direction:row;gap:8px;overflow-x:auto;overflow-y:hidden;padding:0 0 2px;min-height:0;scroll-snap-type:x mandatory}
  .side .panel{flex:0 0 calc((100% - 8px) / 2);max-width:none;padding:12px 14px;align-self:stretch;scroll-snap-align:start}
  .panel .list{flex:1;min-height:0;max-height:none}
  #skills .list{max-height:none}
  .drawer{width:100vw;padding:14px}
  .modal{width:calc(100vw - 20px);padding:16px;max-height:calc(100dvh - 16px)}
  .modal .actions{flex-wrap:wrap}
  .modal .actions .btn{flex:1;min-width:110px}
  .modal pre{max-height:30dvh}
}
/* Very short windows: the side strip would starve the chat, and a panel is
   taller than the strip, so each panel scrolls its own content. */
@media (max-height:640px){
  .side .panel{overflow-y:auto}
  .side .panel .list{max-height:none;flex:0 0 auto}
  .panel{padding:12px 14px}
}
@media (max-height:520px){
  main{grid-template-rows:minmax(0,1fr) 150px}
  .welcome p{display:none}
  .suggestions{display:none}
}
</style>
</head>
<body data-theme="orbit">
<div class="app">
  <header class="bar glass">
    <div class="brand"><span class="dot"></span> harnais <span class="tag">web</span></div>
    <div class="chips">
      <input class="chip input" id="model-input" aria-label="Model" spellcheck="false" autocomplete="off">
      <div class="pick" id="thinking-pick">
        <button type="button" class="chip pick-btn" id="thinking-btn" aria-haspopup="listbox" aria-expanded="false" title="Thinking level">
          <span class="pick-label" id="thinking-label">think off</span><span class="caret">▾</span>
        </button>
        <select class="native-pick" id="thinking-input" aria-label="Thinking level" tabindex="-1">
          <option value="off">think off</option><option value="low">think low</option><option value="medium">think medium</option><option value="high">think high</option>
        </select>
        <div class="pick-menu" id="thinking-menu" role="listbox" aria-label="Thinking level" hidden>
          <button type="button" class="pick-option" role="option" data-value="off"><span><b>Off</b><small>Answer straight away</small></span><span class="check">✓</span></button>
          <button type="button" class="pick-option" role="option" data-value="low"><span><b>Low</b><small>Quick reasoning</small></span><span class="check">✓</span></button>
          <button type="button" class="pick-option" role="option" data-value="medium"><span><b>Medium</b><small>Balanced effort</small></span><span class="check">✓</span></button>
          <button type="button" class="pick-option" role="option" data-value="high"><span><b>High</b><small>Deep reasoning</small></span><span class="check">✓</span></button>
        </div>
      </div>
      <div class="pick" id="permissions-pick">
        <button type="button" class="chip pick-btn" id="permissions-btn" aria-haspopup="listbox" aria-expanded="false" title="Permission mode">
          <span class="pick-label" id="permissions-label">ask</span><span class="caret">▾</span>
        </button>
        <select class="native-pick" id="permissions-input" aria-label="Permission mode" tabindex="-1">
          <option value="allow">ask</option><option value="excluded">deny shell</option><option value="override">allow all</option>
        </select>
        <div class="pick-menu" id="permissions-menu" role="listbox" aria-label="Permission mode" hidden>
          <button type="button" class="pick-option" role="option" data-value="allow"><span><b>Ask</b><small>Confirm each shell command</small></span><span class="check">✓</span></button>
          <button type="button" class="pick-option" role="option" data-value="excluded"><span><b>Deny shell</b><small>Native file tools only</small></span><span class="check">✓</span></button>
          <button type="button" class="pick-option" role="option" data-value="override"><span><b>Allow all</b><small>Never ask for a command</small></span><span class="check">✓</span></button>
        </div>
      </div>
      <span class="chip muted" id="cwd">cwd</span>
      <div class="theme-picker">
        <button class="chip theme-btn" id="theme-btn" aria-haspopup="listbox" aria-expanded="false" title="Theme">
          <span class="swatch orbit" id="theme-swatch"></span><span id="theme-name">Orbit</span><span class="caret">▾</span>
        </button>
        <div class="theme-menu" id="theme-menu" role="listbox" aria-label="Theme" hidden>
          <button class="theme-option" role="option" data-theme="orbit" aria-selected="true"><span class="swatch orbit"></span><span><b>Orbit</b><small>Deep space, cyan</small></span><span class="check">✓</span></button>
          <button class="theme-option" role="option" data-theme="atelier" aria-selected="false"><span class="swatch atelier"></span><span><b>Atelier</b><small>Warm paper, clay</small></span><span class="check">✓</span></button>
          <button class="theme-option" role="option" data-theme="flux" aria-selected="false"><span class="swatch flux"></span><span><b>Flux</b><small>Phosphor green</small></span><span class="check">✓</span></button>
        </div>
      </div>
      <button class="chip" id="skills-btn" title="Skills (Ctrl+K)">Skills</button>
    </div>
  </header>
  <main>
    <section class="chat glass">
      <div class="welcome" id="welcome">
        <span class="kicker">Local agent · your repository</span>
        <h1>What should we build?</h1>
        <p>harnais reads the repo, runs tools and keeps the transcript. Messages typed while it works wait in the queue, ready to edit.</p>
        <div class="suggestions">
          <button data-suggest="Explain the architecture of this project">Explain the architecture</button>
          <button data-suggest="Find and fix a bug in this repository">Find a bug</button>
          <button data-suggest="Write tests for the riskiest module">Write tests</button>
        </div>
      </div>
      <div class="messages" id="messages"></div>
      <div class="stream" id="stream"></div>
      <div class="reasoning" id="reasoning"></div>
      <div class="queue" id="queue"></div>
      <form class="composer" id="composer">
        <textarea id="input" rows="2" placeholder="Ask harnais…  Enter sends, Shift+Enter adds a line"></textarea>
        <div class="composer-actions">
          <span class="hint" id="hint">Enter sends · Shift+Enter newline · Ctrl+K skills</span>
          <button type="button" class="btn ghost" id="stop" hidden>Stop</button>
          <button type="submit" class="btn primary" id="send">Send</button>
        </div>
      </form>
    </section>
    <aside class="side">
      <section class="panel glass"><h2>Activity</h2><div id="activity"></div></section>
      <section class="panel glass"><h2>Context</h2><div id="context"></div></section>
      <section class="panel glass"><h2>Sessions</h2><div id="sessions"></div></section>
      <section class="panel glass"><h2>Skills</h2><div id="skills"></div></section>
      <section class="panel glass"><h2>Notices</h2><div id="notice"></div></section>
    </aside>
  </main>
</div>

<div class="overlay" id="approval" hidden>
  <div class="modal">
    <div class="modal-head">
      <span class="modal-icon" aria-hidden="true">!</span>
      <div><h3>Approval required</h3><p>harnais wants to run this command in your repository.</p></div>
    </div>
    <pre id="approval-command"></pre>
    <p class="modal-diff-label" id="approval-diff-label" hidden>Pending changes · git diff --stat</p>
    <pre id="approval-diff" hidden></pre>
    <p class="modal-hint">Esc denies · Tab moves between answers</p>
    <div class="actions">
      <button class="btn ghost danger" id="deny">Deny</button>
      <button class="btn ghost" id="allow-always" title="Do not ask again for this exact command in this session">Always allow</button>
      <button class="btn primary" id="allow">Allow once</button>
    </div>
  </div>
</div>

<div class="overlay" id="confirm" hidden>
  <div class="modal">
    <h3 id="confirm-title">Replace skill?</h3>
    <pre id="confirm-text"></pre>
    <div class="actions">
      <button class="btn ghost" id="confirm-no">Cancel</button>
      <button class="btn primary" id="confirm-yes">Replace</button>
    </div>
  </div>
</div>

<div class="drawer" id="drawer" hidden>
  <div class="drawer-head"><h2>Skills</h2><button class="icon" id="drawer-close" title="Close">✕</button></div>
  <p class="sub">Installed skills from harnais, Claude Code, Codex, Cursor, Gemini CLI and Copilot, plus the first-party marketplace. Skills from other apps are read-only here. Every skill gets a heuristic scan for remote scripts, destructive commands, secrets and prompt injection before it can be installed — a warning, not an antivirus.</p>
  <div id="drawer-body"></div>
</div>

<script>
const token = new URLSearchParams(location.search).get("token") || "";
const $ = (id) => document.getElementById(id);
let state = null;
let lastVersion = -1;
let editing = null;
let lastQueueSignature = "";
let lastEditing = null;
let remoteSkills = [];

async function api(path, body) {
  const response = await fetch(path + "?token=" + encodeURIComponent(token), {
    method: body ? "POST" : "GET",
    headers: { "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!response.ok) {
    let message = response.status + " " + response.statusText;
    try { message = (await response.json()).error || message; } catch (e) {}
    throw new Error(message);
  }
  return response.json();
}

function escapeHtml(text) {
  return String(text).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

// Renders the assistant's Markdown after escaping it, so the model cannot
// inject HTML; only the markers below become tags.
function formatAssistant(text) {
  return String(text).split("```").map((chunk, index) => {
    if (index % 2 === 1) return "<pre>" + escapeHtml(chunk.replace(/^[\w-]*\n?/, "")) + "</pre>";
    let html = escapeHtml(chunk);
    html = html.replace(/`([^`\n]+)`/g, "<code>$1</code>");
    html = html.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
    html = html.replace(/(^|[^*])\*([^*\n]+)\*/g, "$1<em>$2</em>");
    html = html.replace(/^#### (.+)$/gm, "<h4>$1</h4>");
    html = html.replace(/^### (.+)$/gm, "<h4>$1</h4>");
    html = html.replace(/^## (.+)$/gm, "<h3>$1</h3>");
    html = html.replace(/^# (.+)$/gm, "<h3>$1</h3>");
    html = html.replace(/^[-*] (.+)$/gm, "• $1");
    return html.replace(/\n/g, "<br>");
  }).join("");
}

function nearBottom(el) {
  return el.scrollHeight - el.scrollTop - el.clientHeight < 80;
}

function render(state) {
  document.body.dataset.theme = state.meta.theme;
  document.body.dataset.permissions = state.meta.permissions;
  setTheme(state.meta.theme);
  if (document.activeElement !== $("model-input")) $("model-input").value = state.meta.model;
  if (document.activeElement !== $("thinking-input")) $("thinking-input").value = state.meta.thinking;
  if (document.activeElement !== $("permissions-input")) $("permissions-input").value = state.meta.permissions;
  syncPickLabel("thinking");
  syncPickLabel("permissions");
  $("cwd").textContent = state.meta.cwd;
  $("cwd").title = state.meta.cwd;

  const messages = $("messages");
  const hasContent = state.messages.length > 0 || state.current || state.stream;
  messages.hidden = !hasContent;
  $("welcome").hidden = hasContent;
  const stick = nearBottom(messages);
  messages.innerHTML = state.messages.map((message) => {
    const who = message.role === "user" ? "You" : message.role === "assistant" ? "harnais" : "tool";
    const text = message.role === "assistant" ? formatAssistant(message.text) : escapeHtml(message.text);
    return '<div class="msg ' + message.role + '"><span class="who">' + who + "</span>" + text + "</div>";
  }).join("");
  if (state.current) {
    messages.innerHTML += '<div class="msg user"><span class="who">You · queued now</span>' + escapeHtml(state.current) + "</div>";
  }
  if (stick) messages.scrollTop = messages.scrollHeight;

  $("stream").innerHTML = state.stream
    ? '<div class="msg assistant"><span class="who">harnais</span>' + formatAssistant(state.stream) + '<span class="cursor"></span></div>'
    : "";
  $("reasoning").textContent = state.reasoning ? "◌ " + state.reasoning : "";
  $("stop").hidden = !state.busy;
  $("send").textContent = state.busy ? "Queue" : "Send";
  // A poll must not wipe the result of an action before it can be read.
  if (Date.now() >= hintUntil) {
    $("hint").textContent = state.busy
      ? "Working… Enter queues the message · Stop cancels the turn"
      : "Enter sends · Shift+Enter newline · Ctrl+K skills";
  }

  if (editing && !state.queue.some((item) => item.id === editing)) editing = null;
  const signature = JSON.stringify(state.queue);
  // Rebuilding the queue while a draft is open would wipe the textarea and
  // its caret on every streamed chunk. Only rebuild when the queue or the
  // edited item really changed, and carry the draft over when it does.
  if (!editing || signature !== lastQueueSignature || lastEditing !== editing) {
    const draft = editing ? document.getElementById("edit-" + editing) : null;
    const draftValue = draft ? draft.value : null;
    const focused = draft !== null && document.activeElement === draft;
    const caret = draft ? draft.selectionStart : 0;
    $("queue").innerHTML = state.queue.map((item, index) => {
      if (editing === item.id) {
        return '<div class="qcard"><textarea id="edit-' + item.id + '">' + escapeHtml(item.text) + "</textarea>" +
          '<div class="acts"><button class="icon" data-save="' + item.id + '" title="Save">✓</button>' +
          '<button class="icon" data-cancel="' + item.id + '" title="Cancel">×</button></div></div>';
      }
      return '<div class="qcard"><div class="text">' + escapeHtml(item.text) + "</div>" +
        '<div class="acts">' +
        '<button class="icon" data-up="' + item.id + '" title="Move up"' + (index === 0 ? " disabled" : "") + ">↑</button>" +
        '<button class="icon" data-down="' + item.id + '" title="Move down"' + (index === state.queue.length - 1 ? " disabled" : "") + ">↓</button>" +
        '<button class="icon" data-edit="' + item.id + '" title="Edit">✎</button>' +
        '<button class="icon" data-delete="' + item.id + '" title="Delete">✕</button>' +
        "</div></div>";
    }).join("");
    if (draftValue !== null) {
      const restored = document.getElementById("edit-" + editing);
      if (restored) {
        restored.value = draftValue;
        if (focused) {
          restored.focus();
          restored.setSelectionRange(caret, caret);
        }
      }
    }
    lastQueueSignature = signature;
    lastEditing = editing;
  }

  $("activity").innerHTML = state.activity.length
    ? state.activity.slice().reverse().map((line) => '<div class="item">' + escapeHtml(line) + "</div>").join("")
    : '<div class="empty">No tool calls yet.</div>';

  $("context").innerHTML =
    row("thinking", state.meta.thinking) +
    row("permissions", state.meta.permissions) +
    row("skill", state.meta.active_skill || "none") +
    row("tokens", state.meta.tokens.total + " total") +
    '<button class="btn ghost" id="compact-btn" title="Summarize the history and keep the last turn">Compact context</button>';

  const current = state.meta.session ? state.meta.session.replace(/\.json$/, "") : "current";
  $("sessions").innerHTML =
    '<button class="btn ghost" id="new-session" title="Start a new conversation">New session</button>' +
    row("session", current) +
    '<div class="list">' +
    (state.meta.sessions.length
      ? state.meta.sessions
          .map((file) => {
            const label = file.replace(/\.json$/, "");
            return '<div class="item session" data-session="' + escapeHtml(label) + '" title="Resume this session">' + escapeHtml(label) + "</div>";
          })
          .join("")
      : '<div class="empty">No saved sessions.</div>') +
    "</div>";

  $("skills").innerHTML = state.meta.skills.length
    ? '<div class="list">' + state.meta.skills.map((name) => '<div class="item skill-name">' + escapeHtml(name) + "</div>").join("") + "</div>"
    : '<div class="empty">No skills discovered.</div>';

  $("notice").innerHTML = state.notice.length
    ? state.notice.slice(-4).map((line) => '<div class="notice">' + escapeHtml(line) + "</div>").join("")
    : '<div class="empty">Nothing to report.</div>';

  const approval = $("approval");
  const diff = $("approval-diff");
  const diffLabel = $("approval-diff-label");
  const preview = state.approval_preview;
  diff.textContent = preview || "";
  diff.hidden = !preview;
  diffLabel.hidden = !preview;
  if (state.approval) {
    $("approval-command").textContent = state.approval;
    // Typing must not land in the composer behind the overlay. Focus the
    // safe answer once, when the prompt appears.
    const appeared = approval.hidden;
    approval.hidden = false;
    if (appeared) $("deny").focus();
  } else {
    approval.hidden = true;
  }
}

function row(label, value) {
  return '<div class="row"><span>' + escapeHtml(label) + "</span><span>" + escapeHtml(value) + "</span></div>";
}

async function refresh(force) {
  try {
    const next = await api("/api/state");
    if (!force && next.version === lastVersion) return;
    lastVersion = next.version;
    state = next;
    render(state);
  } catch (error) {
    setHint("Connection lost: " + error.message);
  }
}

$("composer").addEventListener("submit", async (event) => {
  event.preventDefault();
  const input = $("input");
  const text = input.value.trim();
  if (!text) return;
  try {
    await api("/api/send", { text });
    // Clear only after the server took the message. A failed send keeps the
    // draft so it can be retried, and a draft edited meanwhile is left alone.
    if (input.value.trim() === text) {
      input.value = "";
      input.style.height = "auto";
    }
    await refresh(true);
  } catch (error) {
    setHint("Cannot send: " + error.message);
  }
  focusComposer();
});

$("input").addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey) {
    event.preventDefault();
    $("composer").requestSubmit();
  }
});

$("input").addEventListener("input", (event) => {
  const el = event.target;
  el.style.height = "auto";
  el.style.height = Math.min(el.scrollHeight, 220) + "px";
});

$("stop").addEventListener("click", async () => {
  await api("/api/interrupt", {});
  refresh(true).then(focusComposer);
});

const THEMES = { orbit: "Orbit", atelier: "Atelier", flux: "Flux" };
function setTheme(name) {
  const slug = THEMES[name] ? name : "orbit";
  $("theme-name").textContent = THEMES[slug];
  $("theme-swatch").className = "swatch " + slug;
  document.querySelectorAll(".theme-option").forEach((option) => {
    option.setAttribute("aria-selected", String(option.dataset.theme === slug));
  });
}
function closeThemeMenu() {
  $("theme-menu").hidden = true;
  $("theme-btn").setAttribute("aria-expanded", "false");
}
$("theme-btn").addEventListener("click", (event) => {
  event.stopPropagation();
  const menu = $("theme-menu");
  menu.hidden = !menu.hidden;
  $("theme-btn").setAttribute("aria-expanded", String(!menu.hidden));
  if (!menu.hidden) placeMenu($("theme-btn"), menu);
});
$("theme-menu").addEventListener("click", async (event) => {
  const option = event.target.closest("[data-theme]");
  if (!option) return;
  closeThemeMenu();
  try {
    await api("/api/theme", { name: option.dataset.theme });
    await refresh(true);
  } catch (error) {
    setHint("Cannot change theme: " + error.message);
  }
  focusComposer();
});
/* Keep an open menu inside the window: shift it sideways when the anchor is
   near an edge, flip it above the button when there is no room below, and
   cap its height so the last option stays reachable. */
function placeMenu(button, menu) {
  menu.classList.remove("up");
  menu.style.left = "";
  menu.style.right = "";
  menu.style.maxHeight = "";
  const pad = 8;
  const host = menu.parentElement.getBoundingClientRect();
  let rect = menu.getBoundingClientRect();
  if (rect.left < pad) {
    menu.style.right = "auto";
    menu.style.left = (pad - host.left) + "px";
  } else if (rect.right > window.innerWidth - pad) {
    menu.style.left = "auto";
    menu.style.right = (window.innerWidth - pad - host.right) + "px";
  }
  const below = window.innerHeight - host.bottom - pad - 8;
  const above = host.top - pad - 8;
  rect = menu.getBoundingClientRect();
  if (rect.height > below && above > below) {
    menu.classList.add("up");
    if (rect.height > above) menu.style.maxHeight = Math.max(140, above) + "px";
  } else if (rect.height > below) {
    menu.style.maxHeight = Math.max(140, below) + "px";
  }
}
function closePicks() {
  document.querySelectorAll(".pick").forEach((pick) => {
    const menu = pick.querySelector(".pick-menu");
    const btn = pick.querySelector(".pick-btn");
    if (menu) menu.hidden = true;
    if (btn) btn.setAttribute("aria-expanded", "false");
  });
}
function syncPickLabel(name) {
  const select = $(name + "-input");
  const label = $(name + "-label");
  const menu = $(name + "-menu");
  if (!select) return;
  const option = select.selectedOptions[0];
  if (label && option) label.textContent = option.textContent;
  if (menu) {
    menu.querySelectorAll(".pick-option").forEach((item) => {
      item.setAttribute("aria-selected", String(item.dataset.value === select.value));
    });
  }
}
function setupPick(name) {
  const btn = $(name + "-btn");
  const menu = $(name + "-menu");
  const select = $(name + "-input");
  if (!btn || !menu || !select) return;
  const close = () => {
    menu.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };
  btn.addEventListener("click", (event) => {
    event.stopPropagation();
    const open = menu.hidden;
    closePicks();
    closeThemeMenu();
    menu.hidden = !open;
    btn.setAttribute("aria-expanded", String(open));
    if (!open) return;
    placeMenu(btn, menu);
    const items = [...menu.querySelectorAll(".pick-option")];
    const current = items.find((item) => item.dataset.value === select.value) || items[0];
    if (current) current.focus();
  });
  menu.addEventListener("click", (event) => {
    const option = event.target.closest(".pick-option");
    if (!option) return;
    const changed = select.value !== option.dataset.value;
    select.value = option.dataset.value;
    syncPickLabel(name);
    close();
    btn.focus();
    if (changed) select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  menu.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      close();
      btn.focus();
      return;
    }
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    event.preventDefault();
    const items = [...menu.querySelectorAll(".pick-option")];
    const index = items.indexOf(document.activeElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    items[(index + step + items.length) % items.length].focus();
  });
  syncPickLabel(name);
}
setupPick("thinking");
setupPick("permissions");
window.addEventListener("resize", () => {
  if (!$("theme-menu").hidden) placeMenu($("theme-btn"), $("theme-menu"));
  document.querySelectorAll(".pick").forEach((pick) => {
    const menu = pick.querySelector(".pick-menu");
    if (menu && !menu.hidden) placeMenu(pick.querySelector(".pick-btn"), menu);
  });
});
document.addEventListener("click", (event) => {
  if (!$("theme-menu").hidden && !event.target.closest(".theme-picker")) closeThemeMenu();
  if (!event.target.closest(".pick")) closePicks();
});

async function changeSetting(path, body) {
  try {
    await api(path, body);
    await refresh(true);
  } catch (error) {
    setHint("Cannot apply: " + error.message);
  }
}

$("model-input").addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    event.target.blur();
  }
});
$("model-input").addEventListener("change", () => {
  const name = $("model-input").value.trim();
  if (!name || (state && name === state.meta.model)) return;
  changeSetting("/api/model", { name });
});
$("thinking-input").addEventListener("change", (event) => {
  changeSetting("/api/thinking", { level: event.target.value });
});
$("permissions-input").addEventListener("change", (event) => {
  changeSetting("/api/permissions", { mode: event.target.value });
});
function setHint(text) {
  $("hint").textContent = text;
  hintUntil = Date.now() + 5000;
}
let hintUntil = 0;

async function compactContext() {
  setHint("Compacting…");
  try {
    await api("/api/compact", {});
    // Let the fresh state restore the normal hint after a success.
    hintUntil = 0;
    await refresh(true);
  } catch (error) {
    // `ops::compact` already says "cannot compact"; do not say it twice.
    setHint("Cannot compact: " + String(error.message).replace(/^cannot compact:\s*/i, ""));
  }
}
$("context").addEventListener("click", (event) => {
  if (event.target.id === "compact-btn") compactContext();
});

async function sessionAction(body) {
  try {
    await api("/api/session", body);
    await refresh(true);
  } catch (error) {
    setHint("Cannot change session: " + error.message);
  }
  focusComposer();
}
$("sessions").addEventListener("click", (event) => {
  if (event.target.id === "new-session") {
    sessionAction({ op: "new" });
    return;
  }
  const row = event.target.closest("[data-session]");
  if (row) sessionAction({ op: "resume", name: row.dataset.session });
});

// The composer is the only field the user types into; after a modal or a
// button click, focus must come back or the next key goes nowhere.
function focusComposer() {
  // Never steal the keyboard from a pending approval.
  if (!$("approval").hidden) return;
  $("input").focus();
}

$("allow-always").addEventListener("click", async () => {
  await api("/api/approve", { allow: true, always: true });
  refresh(true).then(focusComposer);
});

$("allow").addEventListener("click", async () => {
  await api("/api/approve", { allow: true });
  refresh(true).then(focusComposer);
});

$("deny").addEventListener("click", async () => {
  await api("/api/approve", { allow: false });
  refresh(true).then(focusComposer);
});

$("queue").addEventListener("click", async (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  const id = Number(button.dataset.up || button.dataset.down || button.dataset.edit || button.dataset.delete || button.dataset.save || button.dataset.cancel);
  if (button.dataset.edit) {
    editing = id;
    render(state);
    return;
  }
  if (button.dataset.cancel) {
    editing = null;
    render(state);
    focusComposer();
    return;
  }
  if (button.dataset.save) {
    const text = $("edit-" + id).value.trim();
    try {
      if (text) await api("/api/queue", { op: "edit", id, text });
    } catch (error) {
      setHint("Cannot edit: " + error.message);
    }
    editing = null;
    refresh(true).then(focusComposer);
    return;
  }
  try {
    if (button.dataset.delete) await api("/api/queue", { op: "delete", id });
    if (button.dataset.up) await api("/api/queue", { op: "move", id, delta: -1 });
    if (button.dataset.down) await api("/api/queue", { op: "move", id, delta: 1 });
  } catch (error) {
    // The item may have started while the page still showed it.
    setHint("Cannot update the queue: " + error.message);
  }
  refresh(true);
});

$("welcome").addEventListener("click", (event) => {
  const button = event.target.closest("button[data-suggest]");
  if (!button) return;
  $("input").value = button.dataset.suggest;
  $("composer").requestSubmit();
});

$("drawer-close").addEventListener("click", () => { $("drawer").hidden = true; focusComposer(); });
$("skills-btn").addEventListener("click", () => openSkills());
let pendingConfirm = null;

function askConfirm(title, text) {
  return new Promise((resolve) => {
    $("confirm-title").textContent = title;
    $("confirm-text").textContent = text;
    $("confirm").hidden = false;
    pendingConfirm = resolve;
  });
}

function answerConfirm(value) {
  const resolve = pendingConfirm;
  pendingConfirm = null;
  $("confirm").hidden = true;
  if (resolve) resolve(value);
}

$("confirm-yes").addEventListener("click", () => answerConfirm(true));
$("confirm-no").addEventListener("click", () => answerConfirm(false));

document.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "c" && state && state.busy) {
    event.preventDefault();
    api("/api/interrupt", {}).then(() => refresh(true)).catch((error) => {
      setHint("Cannot stop: " + error.message);
    });
    return;
  }
  // Tab must stay in the approval modal: the page behind it is not active.
  if (event.key === "Tab" && !$("approval").hidden) {
    const buttons = [$("deny"), $("allow-always"), $("allow")];
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement);
    const step = event.shiftKey ? -1 : 1;
    const next = index === -1 ? 0 : (index + step + buttons.length) % buttons.length;
    buttons[next].focus();
    return;
  }
  if (event.key === "Escape") {
    closeThemeMenu();
    closePicks();
    if (!$("confirm").hidden) {
      answerConfirm(false);
      return;
    }
    // Same rule as the terminal shell: Escape is never consent.
    if (!$("approval").hidden) {
      event.preventDefault();
      api("/api/approve", { allow: false }).then(() => refresh(true)).then(focusComposer);
      return;
    }
    $("drawer").hidden = true;
    editing = null;
    if (state) render(state);
    focusComposer();
  }
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
    event.preventDefault();
    openSkills();
  }
});

async function openSkills() {
  const drawer = $("drawer");
  drawer.hidden = false;
  drawer.scrollTop = 0;
  $("drawer-body").innerHTML = '<div class="empty">Loading…</div>';
  try {
    const data = await api("/api/skills");
    const installed = data.installed.map((skill) => skillCard(skill, true)).join("") || '<div class="empty">No skills installed.</div>';
    const catalog = data.catalog.map((skill) => skillCard(skill, false)).join("");
    $("drawer-body").innerHTML =
      "<h2 style='font-size:13px;letter-spacing:.14em;text-transform:uppercase;color:var(--muted)'>Installed</h2>" +
      installed +
      "<h2 style='font-size:13px;letter-spacing:.14em;text-transform:uppercase;color:var(--muted);margin-top:18px'>Marketplace</h2>" +
      catalog +
      "<h2 style='font-size:13px;letter-spacing:.14em;text-transform:uppercase;color:var(--muted);margin-top:18px'>Browse the internet</h2>" +
      "<div class='browse'><input id='browse-query' placeholder='Search the public skills index' autocomplete='off'><button class=\"btn\" id=\"browse-btn\">Browse</button></div>" +
      "<div id='browse-results'><div class='empty'>Search skills.sh by name or task. Install downloads its SKILL.md, scans it, then writes it under .harnais/skills.</div></div>";
    $("browse-btn").addEventListener("click", browseSkills);
    $("browse-query").addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        browseSkills();
      }
    });
  } catch (error) {
    $("drawer-body").innerHTML = '<div class="empty">' + escapeHtml(error.message) + "</div>";
  }
}

async function browseSkills() {
  const query = $("browse-query").value.trim();
  if (query.length < 2) {
    $("browse-results").innerHTML = '<div class="empty">Type at least 2 characters.</div>';
    return;
  }
  $("browse-results").innerHTML = '<div class="empty">Searching the internet…</div>';
  try {
    const data = await api("/api/skills/browse", { query });
    remoteSkills = data.results || [];
    $("browse-results").innerHTML = remoteSkills.length
      ? remoteSkills.map(remoteSkillCard).join("")
      : '<div class="empty">No skill found.</div>';
  } catch (error) {
    $("browse-results").innerHTML = '<div class="empty">' + escapeHtml(error.message) + "</div>";
  }
}

function remoteSkillCard(skill, index) {
  const installs = Number(skill.installs || 0).toLocaleString();
  return '<div class="skill"><div class="top"><span class="name">' + escapeHtml(skill.name) +
    '</span><span class="badge info">web</span></div><div class="desc">' + escapeHtml(skill.description) +
    '</div><div class="meta">' + escapeHtml(skill.source) + " · " + installs + " installs</div>" +
    '<div class="acts"><button class="btn primary" data-remote="' + index + '">Install</button></div></div>';
}

function skillCard(skill, installed) {
  const scan = skill.scan || { verdict: "clean", findings: [] };
  const findings = scan.findings.length
    ? "<ul class='findings'>" + scan.findings.map((f) => "<li><b>" + escapeHtml(f.severity) + "</b> " + escapeHtml(f.rule) + ": " + escapeHtml(f.detail) + "</li>").join("") + "</ul>"
    : "";
  const source = skill.source ? "<div class='meta'>from " + escapeHtml(skill.source) + "</div>" : "";
  const actions = installed
    ? '<button class="btn" data-activate="' + escapeHtml(skill.name) + '">Use</button>' +
      (skill.managed
        ? '<button class="btn ghost" data-remove="' + escapeHtml(skill.name) + '">Remove</button>'
        : '<span class="badge info">read-only</span>')
    : skill.installed
      ? '<button class="btn ghost" disabled>Installed</button>'
      : skill.on_disk
        ? '<button class="btn primary" data-replace="' + escapeHtml(skill.name) + '">Replace</button>'
        : '<button class="btn primary" data-install="' + escapeHtml(skill.name) + '">Install</button>';
  return '<div class="skill"><div class="top"><span class="name">' + escapeHtml(skill.name) +
    '</span><span class="badge ' + escapeHtml(scan.verdict) + '">' + escapeHtml(scan.verdict) + "</span></div>" +
    '<div class="desc">' + escapeHtml(skill.description) + "</div>" +
    '<div class="meta">tools: ' + escapeHtml(skill.tools || "all") + "</div>" + source +
    '<div class="acts">' + actions + "</div>" + findings + "</div>";
}

async function replaceSkill(name) {
  const scan = await api("/api/skills/scan", { name });
  const dangerous = scan.verdict === "dangerous";
  const ok = await askConfirm(
    "Replace skill?",
    "'" + name + "' already exists on disk" + (dangerous ? " and its scan is dangerous" : "") +
      ". The marketplace copy will overwrite your local file. Continue?"
  );
  if (!ok) return false;
  await api("/api/skills/install", { name, replace: true, force: dangerous });
  return true;
}

$("drawer").addEventListener("click", async (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  try {
    if (button.dataset.remote) {
      const skill = remoteSkills[Number(button.dataset.remote)];
      if (!skill) return;
      try {
        await api("/api/skills/browse/install", { source: skill.source, slug: skill.slug });
      } catch (error) {
        const message = String(error.message);
        if (message.includes("already exists")) {
          if (!confirm("Replace existing skill '" + skill.name + "'?")) return;
          await api("/api/skills/browse/install", { source: skill.source, slug: skill.slug, replace: true });
        } else if (message.includes("dangerous")) {
          if (!confirm("This skill is flagged dangerous. Install anyway?")) return;
          await api("/api/skills/browse/install", { source: skill.source, slug: skill.slug, force: true });
        } else {
          throw error;
        }
      }
      await openSkills();
      refresh(true);
    }
    if (button.dataset.install) {
      const name = button.dataset.install;
      const scan = await api("/api/skills/scan", { name });
      if (scan.verdict === "dangerous" && !confirm("This skill is flagged dangerous. Install anyway?")) return;
      try {
        await api("/api/skills/install", { name, force: scan.verdict === "dangerous" });
      } catch (error) {
        // The directory can appear between the drawer render and the click;
        // ask for the replacement instead of leaving the install stuck.
        if (!String(error.message).includes("already exists")) throw error;
        if (!(await replaceSkill(name))) return;
      }
      await openSkills();
      refresh(true);
    }
    if (button.dataset.replace) {
      if (!(await replaceSkill(button.dataset.replace))) return;
      await openSkills();
      refresh(true);
    }
    if (button.dataset.remove) {
      if (!confirm("Remove skill '" + button.dataset.remove + "'?")) return;
      await api("/api/skills/remove", { name: button.dataset.remove });
      await openSkills();
      refresh(true);
    }
    if (button.dataset.activate) {
      await api("/api/skill", { name: button.dataset.activate });
      refresh(true);
    }
  } catch (error) {
    alert(error.message);
  }
});

// A native window opens with no address bar to click: start in the field the
// user needs.
refresh(true).then(focusComposer);
setInterval(() => refresh(false), 700);
</script>
</body>
</html>
"##;
