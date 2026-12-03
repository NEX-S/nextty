"use strict";
const $ = s => document.querySelector(s);
const icon = (name, cls="") => `<svg class="i ${cls}" aria-hidden="true"><use href="#i-${name}"></use></svg>`;
const esc = s => String(s).replace(/[&<>"]/g, c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"})[c]);
const scenes = {
  running:["多 Agent","workflow","running"],
  editing:["执行中修改","file-pen-line","watch"],
  review:["结束后审阅","file-diff","review"],
  watch:["monitor 等待","radar","watch"],
  resources:["系统 Monitor","activity","resources"],
  close:["关闭确认","log-out","close"]
};
const modes = {before:"优化前",after:"优化后",pair:"并排对照"};
const files = [
  {path:"src/limits.rs",mark:"M",lines:[
    [" ","pub const MAX_RETRIES: u8 = 3;"],[" ",""],[" ","pub fn can_retry(attempt: u8) -> bool {"],
    ["-","    attempt <= MAX_RETRIES"],["+","    attempt < MAX_RETRIES"],[" ","}"]
  ]},
  {path:"tests/retry.rs",mark:"A",lines:[
    ["+","use workspace::can_retry;"],["+",""],["+","#[test]"],["+","fn stops_at_limit() {"],
    ["+","    assert!(!can_retry(3));"],["+","}"]
  ]},
  {path:"NOTES.md",mark:"",lines:[[" ","# Retry boundary"],[" ",""],[" ","Allow attempts 0, 1 and 2."],[" ","Stop at MAX_RETRIES."]]}
];
const params=new URLSearchParams(location.hash.slice(1));
let scene=Object.hasOwn(scenes,params.get("scene"))?params.get("scene"):"review";
let mode=Object.hasOwn(modes,params.get("view"))?params.get("view"):"after";
let s; const seen=new Set();
function initial() {
  return {file:0,diff:scene==="review",variant:({running:"parallel",editing:"pending",review:"passed",watch:"waiting",close:"dirty"})[scene],
    tree:scene!=="resources",agent:scene!=="resources",term:true,folders:[true,true],modelDraft:"",close:scene==="close"?"choose":"",
    end:"",sys:"overview",metric:0,range:"60s",watch:"file",command:0,opened:new Set(),baseDiff:false};
}
s=initial();
function btn(action,label,content,cls="",value="",extra="") {
  return `<button type="button" class="${cls}" data-act="${action}" data-val="${value}" aria-label="${esc(label)}" title="${esc(label)}" ${extra}>${content}</button>`;
}
const ib=(a,label,ico,active)=>btn(a,label,icon(ico),"icon-button","",active===undefined?"":`aria-pressed="${active}"`);
const option=(a,label,val,active)=>btn(a,label,label,"",val,`aria-pressed="${active}"`);
const status=(label,ico,cls)=>`<span class="state ${cls}">${icon(ico)}${label}</span>`;
const divider=(label,meta,body)=>`<section class="rule-section"><h4 class="section-label">${label}<small>${meta}</small></h4>${body}</section>`;
const changed=()=>scene==="review"?[0,1]:scene==="watch"||scene==="editing"&&s.variant==="written"?[0]:[];
const count=(file,sign)=>files[file].lines.filter(x=>x[0]===sign).length;
function stats(ids){return `<span class="stats"><span class="plus">+${ids.reduce((n,id)=>n+count(id,"+"),0)}</span><span class="minus">−${ids.reduce((n,id)=>n+count(id,"-"),0)}</span></span>`}
const details=(key,label,body,cls="")=>`<details data-key="${key}" class="${cls}" ${s.opened.has(key)?"open":""}><summary class="disclose">${icon("chevron-right","chev")}${label}</summary><div class="leaf-detail">${body}</div></details>`;
function nav() {
  $("#modes").innerHTML=Object.entries(modes).map(([k,v])=>btn("mode",v,(k==="pair"?icon("columns-2"):"")+v,"",k,`aria-pressed="${k===mode}"`)).join("");
  $("#scenes").innerHTML=Object.entries(scenes).map(([k,[label,ico]],i)=>btn("scene",label,`<span class="idx">0${i+1}</span>${icon(ico)}${label}`,"sc",k,k===scene?'aria-current="page"':"")).join("");
}
const variants = {
  running:[["parallel","并行中"],["returned","均已返回"]],
  editing:[["pending","写入中"],["written","已写入"]],
  review:[["passed","验证通过"],["failed","验证失败"],["unchecked","未验证"]],
  watch:[["waiting","等待中"],["changed","版本已变化"],["cancelled","已取消"]],
  command:[["waiting","等待中"],["changed","已退出"],["timeout","等待超时"]],
  close:[["dirty","有未保存草稿"],["clean","无草稿"]]
};
function header(){
  $("#scene-index").textContent="0"+(Object.keys(scenes).indexOf(scene)+1)+" / 06";
  $("#scene-title").textContent=scenes[scene][0];
  const opts=variants[scene==="watch"&&s.watch==="command"?"command":scene];
  $("#variants").innerHTML=mode!=="before"&&opts?`<label for="state-select">样例状态</label><select id="state-select" aria-label="样例状态">${opts.map(([v,l])=>`<option value="${v}" ${v===s.variant?"selected":""}>${l}</option>`).join("")}</select>`:"";
}
function before(){
  const file=s.baseDiff&&scene==="review"?"diff":scenes[scene][2];
  const url="assets/ui-before/"+file+".png";
  const sample={running:"委派中",editing:"已写入",review:s.baseDiff?"文件差异":"变更汇总",watch:"等待中",resources:"本机资源",close:"未保存草稿"}[scene];
  const switcher=scene==="review"?option("baseline","汇总","list",!s.baseDiff)+option("baseline","差异","diff",s.baseDiff):"";
  return `<figure class="frame"><figcaption class="frame-head">${icon("square-terminal")}<b>优化前</b><span class="source">ANSI 实录 · ${sample}</span><span class="push"></span>${switcher}<a href="${url}" target="_blank" rel="noopener" title="打开原图" aria-label="打开原图">${icon("arrow-up-right")}</a></figcaption><div class="frame-body before-body"><img src="${url}" width="1152" height="648" alt="${scenes[scene][0]}：当前版本的真实终端画面"></div></figure>`;
}
function toolbar(){
  return `<header class="bar">${icon("panels-top-left")}<span class="project">workspace</span><span class="branch">${icon("git-branch")}main</span><div class="bar-tools">${scene==="resources"?"":ib("tree","显示或隐藏文件树","panel-left",s.tree)}${ib("term","显示或隐藏终端","panel-bottom",s.term)}${scene==="resources"?"":ib("agent","显示或隐藏 Agent","panel-right",s.agent)}<span class="sep"></span>${ib("open-close","关闭工作区","x")}</div></header>`;
}
function fileRow(id,child){
  const f=files[id],mark=changed().includes(id)?f.mark:scene==="close"&&s.variant==="dirty"&&id===0?"●":"";
  return btn("file",f.path,`${icon(id===2?"file-text":"file-code-2")}${f.path.split("/").pop()}<i class="mark">${mark}</i>`,"file-row"+(child?" child":""),id,`aria-current="${s.file===id}"`);
}
function tree(){
  let folders=(scene==="review"?["src","tests"]:["src"]).map((n,i)=>btn("folder",n,`${icon(s.folders[i]?"chevron-down":"chevron-right")}${icon(s.folders[i]?"folder-open":"folder")}<span>${n}</span>`,"file-row",i,`aria-expanded="${s.folders[i]}"`)+(s.folders[i]?fileRow(i,true):"")).join("");
  return `<aside class="tree"><div class="pane-title">${icon("folder-tree")}文件</div><div class="tree-body">${folders}${fileRow(2,false)}</div></aside>`;
}
function hl(t) {
  return esc(t).replace(/\b(pub|fn|const|use|u8|bool|MAX_RETRIES|can_retry|stops_at_limit|3)\b/g,(x)=>`<span class="${x==="3"?"num":/^(u8|bool)$/.test(x)?"ty":/^(can_retry|stops_at_limit)$/.test(x)?"fn":"kw"}">${x}</span>`);
}
function codeLine(sign,a,b,t){
  let line=hl(t);
  if(sign!==" "&&t.includes("attempt")&&t.includes("MAX_RETRIES")) line=line.replace(/&lt;=?/, m=>`<em class="tok-${sign==="+"?"add":"del"}">${m}</em>`);
  return `<div class="code-line ${sign==="+"?"add":sign==="-"?"del":""}"><span class="ln">${a}</span><span class="ln">${b}</span><span class="sign">${sign==="-"?"−":sign}</span><code>${line||" "}</code></div>`;
}
function editor(){
  const f=files[s.file],has=changed().includes(s.file),diff=s.diff&&has,seg=has?`<div class="mini-tabs">${option("doc","文件","text",!diff)}${option("doc","差异","diff",diff)}</div>`:"";
  let old=0,now=0;
  const lines=diff?f.lines.map(([sign,t])=>codeLine(sign,sign==="+"?"":++old,sign==="-"?"":++now,t)).join("")
    :f.lines.filter(x=>x[0] !== (has?"-":"+")).map(([,t],i)=>codeLine(" ","",i+1,t)).join("");
  return `<section class="doc"><div class="doc-tabs"><div class="doc-tab">${icon("file-code-2")}${f.path.split("/").pop()}${has?`<span class="mark">${f.mark}</span>`:""}</div></div><div class="doc-sub"><span>${f.path}</span>${diff?stats([s.file]):""}${seg}</div><div class="code-scroll">${diff?`<div class="hunk">@@ −${old?"1":"0"},${old} +1,${now} @@</div>`:""}<div class="code-lines">${lines}</div></div></section>`;
}
const proc=[
  ["cargo test --test retry","已结束","0","4.2 s","01",'<span class="good">test stops_at_limit ... ok</span>'],
  ["cargo check --workspace","运行中","—","8.6 s","02",'<span>Checking workspace v0.1.0</span>'],
  ["bash","状态未知","—","—","03",'<span>无命令边界记录</span>']
];
function terminal(){
  let out="",pane="01";
  if(scene==="resources"){
    let [cmd,_,exit,__,p,line]=proc[s.command];pane=p;
    out=`<span class="prompt">workspace $</span> ${cmd}<br>${line}`+(exit==="0"?'<br><span class="muted">exit 0</span>':"");
  } else if(scene==="review"){
    out=s.variant==="unchecked"?'<span class="prompt">workspace $</span> <span class="cursor"></span>':
      `<span class="prompt">workspace $</span> cargo test --test retry<br>test stops_at_limit ... <span class="${s.variant==="passed"?"good":"bad"}">${s.variant==="passed"?"ok":"FAILED"}</span><br><span class="muted">exit ${s.variant==="passed"?"0":"101"}</span>`;
  } else if(scene==="watch"&&s.watch==="command"){
    out=`<span class="prompt">workspace $</span> cargo test --test retry<br>${s.variant==="changed"?'<span class="good">test result: ok · exit 0</span>':'running 1 test…'}`;
  } else out='<span class="prompt">workspace $</span> <span class="cursor"></span>';
  return `<section class="terminal"><div class="pane-title">${icon("terminal")}终端 <span class="right">pane ${pane} · bash</span></div><div class="t-output">${out}</div></section>`;
}
function changeRow(id,review){
  const f=files[id];
  return btn("change",`查看 ${f.path} 的差异`,`<span class="mark">${f.mark}</span><span>${f.path}</span>${review&&seen.has(id)?icon("check","good"):""}${stats([id])}`,"file-change",id,`aria-current="${s.file===id&&s.diff}"`);
}
function agentContent(){
  const at=(state,ico,col,duration,body)=>`<div class="task-head">${status(state,ico,col)}<time>${duration}</time></div><h3>修正重试边界</h3>${body}`;
  if(scene==="running"){
    const done=s.variant==="returned";
    return at(done?"已收齐结果":"并行调查",done?"circle-check":"workflow",done?"good":"warn",done?"00:12":"00:08",
      divider("子任务","只读 · "+(done?"2":"1")+"/2",
        details("bounds",`<span class="child-name">重试条件</span><span class="end">${status("已返回","check","good")}</span>`,`<code>src/limits.rs:4</code><br>等于上限时仍会再试一次。`,"task-row")+
        details("spec",`<span class="child-name">边界用例</span><span class="end">${status(done?"已返回":"读取中",done?"check":"timer",done?"good":"warn")}</span>`,`<code>NOTES.md:3</code><br>${done?"约定允许第 0、1、2 次尝试。":"核对允许的尝试次数。"}`,"task-row"))+
      divider("主 Agent","dev",`<div class="evidence">${done?"已收齐两项证据，下一步修改边界判断。":"等待边界用例返回。写入尚未开始。"}</div>`));
  }
  if(scene==="editing"){
    let done=s.variant==="written";
    return at(done?"已写入":"正在修改",done?"check":"file-pen-line",done?"good":"warn",done?"00:18":"00:16",
      divider("本轮写入",done?"1 个文件":"1 项进行中",
        done?changeRow(0,false):`<div class="command-row">${icon("file-pen-line","warn")}<code>src/limits.rs</code><span class="state warn push">写入中</span></div>`)+
      divider("记录","",details("write",`<span>edit_file</span><span class="end muted">${done?"已落盘":"待回执"}</span>`,`<code>src/limits.rs:4</code><br>${done?"替换 1 行。":"尚未计入文件汇总。"}`))+
      (done?'<div class="evidence">尚未运行验证。</div>':""));
  }
  if(scene==="watch")return watchPanel(at);
  const verified=s.variant==="passed"?"验证通过":s.variant==="failed"?"验证失败":"未验证";
  const passed=s.variant==="passed",failed=s.variant==="failed",ids=changed();
  return at(verified,passed?"circle-check":failed?"circle-alert":"circle-pause",passed?"good":failed?"bad":"warn","00:42",
    '<div class="evidence">到达上限时停止重试，并补上边界用例。</div>'+
    divider(`本轮变更 · ${ids.length} 个文件`,stats(ids),ids.map(i=>changeRow(i,true)).join("")+
      `<div class="agent-actions"><span class="read-count">${seen.size}/${ids.length} 已查看</span>${btn("seen",seen.has(s.file)?"取消已查看":"标记已查看",icon(seen.has(s.file)?"check-check":"eye")+(seen.has(s.file)?"已查看":"标记已查看"),"action"+(seen.has(s.file)?" good done":""),"",ids.includes(s.file)?`aria-pressed="${seen.has(s.file)}"`:"disabled")}</div>`)+
    divider("验证",passed?"exit 0":failed?"exit 101":"—",s.variant==="unchecked"?'<div class="evidence">没有本次修改的验证结果。</div>':details("check",`<code>cargo test --test retry</code>`,passed?'<span class="good">stops_at_limit · ok</span>':'<span class="bad">stops_at_limit · FAILED</span>')) );
}
function watchPanel(at){
  const file=s.watch==="file",v=s.variant,waiting=v==="waiting";
  const label=waiting?"等待中":v==="changed"?(file?"已触发":"已退出"):v==="cancelled"?"已取消":"等待超时";
  const tool=file?"monitor":"terminal_read";
  const info=file?[["目标","build/ready.flag"],["原版本","missing"],["现版本",waiting||v==="cancelled"?"—":"4ea1c…"]]:
    [["命令","cargo test --test retry"],["窗格 / 命令","01 / #18"],["退出码",v==="changed"?"0":"—"]];
  return at(label,waiting?"timer":v==="changed"?"check":"circle-pause",waiting?"warn":v==="changed"?"good":"muted",waiting?"00:12":"00:18",
    `<div class="mini-tabs watch-tabs">${option("watch","文件变化","file",file)}${option("watch","命令退出","command",!file)}</div>`+
    divider(tool,file?"文件观察":"命令观察",`<dl class="watch-facts">${info.map(([a,b])=>`<dt>${a}</dt><dd>${b}</dd>`).join("")}</dl>`+
      `<div class="evidence">${file?(waiting?"等待文件首次出现。":v==="cancelled"?"观察已取消，文件未改动。":"已观察到新版本。"):(v==="timeout"?"等待已超时；没有退出回执，进程未被终止。":v==="changed"?"窗格已报告成功退出。":"等待命令 #18 的退出回执。")}</div>`)+
    divider("本轮变更","1 个文件",changeRow(0,false)));
}
function agent(){
  const body=scene==="close"||scene==="resources"?`<div class="task-head">${status("就绪","square-terminal","muted")}</div><h3>当前会话</h3>`:agentContent();
  return `<aside class="agent"><div class="pane-title">${icon("workflow")}Agent<span class="profile">dev</span></div><div class="agent-scroll"><div class="agent-inner">${body}</div></div><label class="composer">${icon("terminal")}<input aria-label="本地对话草稿" placeholder="写下任务…" value="${esc(s.modelDraft)}"></label></aside>`;
}
const metricData=[
  ["CPU","cpu",[23,28,25,30,27,18,23,42,48,36,39,28,31,26,33,29,31,45,39,36,38,34,32,34],"34","%","100%"],
  ["内存","memory-stick",[61,60,60,59,60,60,61,61,62,62,62,63,62,64,63,62,63,63,64,64,64,65,65,64],"10.2","GiB","16 GiB"],
  ["磁盘写入","hard-drive",[8,8,9,14,15,13,18,15,21,36,22,18,21,17,25,61,28,24,31,23,20,24,21,20],"6.4","MiB/s","32 MiB/s"],
  ["网络接收","network",[23,23,22,22,19,23,22,25,21,20,27,25,32,28,20,17,18,25,22,23,25,18,20,21],"1.7","MiB/s","8 MiB/s"]
];
function resources(){
  const isSys=s.sys==="overview",m=metricData[s.metric],ns=m[2];
  const samples=s.range==="60s"?ns:[...ns.slice(5).reverse(),...ns.filter((_,i)=>i%2===0),...ns];
  const pts=samples.map((v,i)=>`${i*400/(samples.length-1)},${58-v*.55}`).join(" ");
  const metrics=`<div class="metrics">${metricData.map(([n,ico,_,val,unit],i)=>btn("metric",n,`<span>${icon(ico)}${n}</span><strong>${val}</strong><small>${unit}</small>`,"metric",i,`aria-pressed="${s.metric===i}"`)).join("")}</div>`;
  const chart=`<div class="chart-title"><strong>${m[0]}</strong><div class="mini-tabs">${option("range","60s","60s",s.range==="60s")}${option("range","5m","5m",s.range==="5m")}</div></div><div class="graph"><div class="axis"><span>${m[5]}</span><span>0</span></div><svg role="img" aria-label="${m[0]}，过去 ${s.range} 趋势" viewBox="0 0 400 60" preserveAspectRatio="none"><path d="M0 1H400 M0 30H400 M0 59H400" stroke="#383e37" fill="none" stroke-dasharray="2 4"/><polyline points="${pts}" fill="none" stroke="#acbf9e" stroke-width="1.6" vector-effect="non-scaling-stroke"/></svg></div><div class="time-axis"><span>−${s.range}</span><span>现在</span></div>`;
  const processes=`<div class="rule-section"><h4 class="section-label">进程 <small>本机</small></h4><table class="table"><thead><tr><th>进程</th><th>PID</th><th>CPU %</th><th>RSS MiB</th></tr></thead><tbody>${[["rustc","2184","23.8","314"],["nextty","1420","4.1","62"],["bash","1482","0.1","6"]].map(row=>`<tr>${row.map(c=>`<td class="mono">${c}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`;
  const commands=`<table class="table commands"><thead><tr><th>终端命令</th><th>窗格</th><th>状态</th><th>耗时</th><th>Exit</th></tr></thead><tbody>${proc.map(([cmd,state,exit,time,pane],i)=>`<tr class="${s.command===i?"picked":""}"><td>${btn("command",`查看窗格 ${pane}`,icon("square-terminal")+`<span>${cmd}</span>`,"cmd-link",i)}</td><td class="mono">${pane}</td><td class="${i===0?"good":i===1?"warn":"muted"}">${state}</td><td class="mono">${time}</td><td class="mono">${exit}</td></tr>`).join("")}</tbody></table>`;
  return `<section class="system"><div class="system-head">${icon("activity")}<h3>Monitor</h3><div class="sys-nav">${option("sys","本机资源","overview",isSys)}${option("sys","终端命令","commands",!isSys)}</div></div>${isSys?metrics+chart+processes:commands}</section>`;
}
function popup(){
  if(!s.close) return "";
  const dirty=scene==="close"&&s.variant==="dirty",kill=s.close==="terminate";
  return `<div class="shade"><section class="dialog" role="dialog" aria-modal="true" aria-labelledby="dialog-title"><div class="dialog-top">${icon(kill?"circle-alert":"log-out",kill?"bad":"muted")}<h3 id="dialog-title">${kill?"终止会话？":"关闭工作区？"}</h3></div><div class="facts">${kill?"将停止进程并删除终端历史。":"workspace · 分离后进程继续运行"}</div>${dirty?'<p class="warning">limits.rs 有未保存的修改，关闭后会丢失。</p>':""}<div class="dialog-actions">${kill?btn("cancel-close","取消终止","取消","action primary")+btn("end","确认终止会话","终止会话","action bad","terminate"):
    btn("confirm-kill","终止会话并删除终端历史","终止会话…","action danger")+btn("end","分离窗口，进程和历史保留","分离窗口","action"+(dirty?"":" primary"),"detach")+btn("cancel-close",dirty?"返回编辑":"取消关闭",dirty?"返回编辑":"取消","action"+(dirty?" primary":""))}</div></section></div>`;
}
function after(){
  const off=`${s.tree?"":" no-tree"}${s.agent?"":" no-agent"}${s.term?"":" no-term"}`;
  const body=s.end?`<div class="interlude"><h3>${s.end==="detach"?"窗口已分离":"会话已终止"}</h3><p>${s.end==="detach"?"进程继续运行 · nextty attach workspace":"进程与终端历史已清除"}</p>${btn("reset","重播关闭预览",icon("rotate-ccw")+"重播","action")}</div>`:
    `${toolbar()}<div class="shell">${tree()}<div class="center">${scene==="resources"?resources():editor()}${terminal()}</div>${agent()}</div><div class="foot"><span class="dot"></span>Local<span>workspace</span><span class="push"></span>${scene==="resources"?"本机采样":s.file===2?"Markdown":"Rust"}<span>UTF-8</span></div>${popup()}`;
  return `<figure class="frame"><figcaption class="frame-head">${icon("panels-top-left")}<b>优化后</b><span class="source">交互原型 · 样例数据</span></figcaption><div class="frame-body workbench${off}">${body}</div></figure>`;
}
function redraw(){
  const box=$("#previews"); box.className=mode==="pair"?"pair":"";
  box.innerHTML=(mode!=="after"?before():"")+(mode!=="before"?after():"");
}
function render(){nav();header();redraw()}
function storeRoute(){history.replaceState(null,"","#scene="+scene+"&view="+mode)}
document.addEventListener("change",e=>{
  if(e.target.id!=="state-select")return;
  s.variant=e.target.value;
  if(scene==="editing"&&s.variant==="pending")s.diff=false;
  if(scene==="close"){s.end="";s.close="choose"}
  header();redraw();(s.close?$(".dialog .primary"):$("#state-select")).focus({preventScroll:true});
});
document.addEventListener("input",e=>{if(e.target.matches(".composer input"))s.modelDraft=e.target.value});
document.addEventListener("toggle",e=>{
  if(e.target.matches("details[data-key]")&&e.target.isConnected){
    const k=e.target.dataset.key;e.target.open?s.opened.add(k):s.opened.delete(k);
  }
},true);
document.addEventListener("click",e=>{
  const b=e.target.closest("button[data-act]");if(!b)return;
  const {act,val}=b.dataset;
  switch(act){
    case "scene": scene=val;s=initial();seen.clear();break;
    case "mode":mode=val;break;
    case "baseline":s.baseDiff=val==="diff";break;
    case "tree":case "agent":case "term":s[act]=!s[act];break;
    case "folder":s.folders[+val]=!s.folders[+val];break;
    case "file":case "change":s.file=+val;s.diff=act==="change";if(act==="change"&&scene==="review")s.baseDiff=true;break;
    case "doc":s.diff=val==="diff";break;
    case "seen":seen.has(s.file)?seen.delete(s.file):seen.add(s.file);break;
    case "watch":s.watch=val;s.variant="waiting";break;
    case "metric":s.metric=+val;break;
    case "range":s.range=val;break;
    case "sys":s.sys=val;break;
    case "command":s.command=+val;s.term=true;break;
    case "open-close":s.close="choose";break;
    case "cancel-close":s.close="";break;
    case "confirm-kill":s.close="terminate";break;
    case "end":s.close="";s.end=val;break;
    case "reset":s=initial();break;
  }
  storeRoute();render();
  const focus=s.close&&mode!=="before"?$(".dialog .primary"):act==="cancel-close"?$('[data-act="open-close"]'):
    document.querySelector(`[data-act="${act}"][data-val="${val}"]`);
  focus?.focus({preventScroll:true});
});
document.addEventListener("keydown",e=>{
  if(!s.close||mode==="before")return;
  if(e.key==="Escape"){e.preventDefault();s.close="";redraw();$('[data-act="open-close"]')?.focus()}
  if(e.key==="Tab"&&e.target.closest(".dialog")){
    const buttons=[...document.querySelectorAll(".dialog button")],i=buttons.indexOf(e.target);
    if(e.shiftKey&&i===0||!e.shiftKey&&i===buttons.length-1){e.preventDefault();buttons[e.shiftKey?buttons.length-1:0].focus()}
  }
});
render();
if(s.close&&mode!=="before")$(".dialog .primary")?.focus({preventScroll:true});
