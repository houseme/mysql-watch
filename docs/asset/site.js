'use strict';
const $=id=>document.getElementById(id);
const labels=[...document.querySelectorAll('[data-zh]')];
const english=labels.map(el=>el.textContent);
const tabs=[...document.querySelectorAll('.tabs button')];
const series=[
 [[1,2,1,4,2,2,3,1,3,5,4,7,3,4,5,4,8,5,9,7,11,18,10,6,7,4,6,3,5,2,3],[1,2,3,1,1,2,1,2,3,1,1,2,4,1,3,1,2,2,1,4,2,3,2,4,2,1,2,1,1,1,2]],
 [[0,0,0,1,0,0,0,1,0,0,2,0,0,1,0,1,2,4,3,7,12,23,19,13,8,3,1,0,0,0,0],[0,0,1,0,0,0,0,0,1,1,0,0,1,0,0,0,1,2,1,0,1,0,0,0,0,0,0,0,0,0,0]],
 [[3,5,8,6,7,9,10,18,12,30,8,4,6,7,16,28,53,96,140,194,220,260,304,370,460,16,4,8,7,5,3],[2,4,2,1,9,15,20,30,8,4,6,7,9,11,25,32,10,3,1,5,3,2,4,1,1,2,3,1,2,3,1]]
];
let panel=0;
let zh=new URLSearchParams(location.search).get('lang')==='zh';
function plot(){
 const node=$('node').selectedIndex, values=series[panel][node],peak=Math.max(...values);
 const total=values.reduce((a,b)=>a+b,0);
 const titles=zh?['慢查询总数','元数据锁等待峰值','最长事务时长']:['Slow queries recorded','Peak metadata lock waits','Longest transaction'];
 const notes=zh?['按耗时和扫描行数找出值得优先排查的查询。','查看等待对象，区分直接锁等待与候选阻塞关系。','结合空闲连接和语句历史，排查长时间未提交的事务。']:['Compare duration and rows examined to decide which query to inspect first.','Inspect waiting objects and separate observed waits from suspected blockers.','Check idle sessions and statement history for transactions left open.'];
 tabs.forEach((tab,i)=>tab.setAttribute('aria-pressed',i===panel));
 const box=$('insight');box.replaceChildren();
 for(const [tag,text] of [['span',titles[panel]],['b',panel?peak+(panel===2?(zh?' 秒':' s'):''):total],['p',notes[panel]]]){
  const el=document.createElement(tag);el.textContent=text;box.append(el);
 }
 const points=values.map((v,i)=>[i*720/(values.length-1),155-135*v/peak]);
 const line=points.map(p=>p.join(',')).join(' L');
 const [x,y]=points[values.indexOf(peak)];
 $('chart').innerHTML='<defs><linearGradient id="fill" x2="0" y2="1"><stop stop-color="#ff712b" stop-opacity=".5"/><stop offset="1" stop-color="#ff712b" stop-opacity="0"/></linearGradient></defs><path d="M'+line+' V160 H0Z" fill="url(#fill)"/><path d="M'+line+'" stroke="#ff793c" stroke-width="2.5" vector-effect="non-scaling-stroke"/><circle cx="'+x+'" cy="'+y+'" r="9" fill="#ff77384d"/><circle cx="'+x+'" cy="'+y+'" r="4" stroke="#fff" fill="#ff702e"/>';
}
function translate(){
 document.documentElement.lang=zh?'zh-CN':'en';
 document.title=zh?'MySQL Watch · 慢查询、事务与锁等待监控':'MySQL Watch — Slow query and lock monitoring';
 labels.forEach((el,i)=>el.textContent=zh?el.dataset.zh:english[i]);
 $('lang').querySelector('span').textContent=zh?'EN':'中文';
 $('lang').setAttribute('aria-label',zh?'Switch to English':'切换到中文');
 $('menu').setAttribute('aria-label',zh?'菜单':'Menu');
 $('node').setAttribute('aria-label',zh?'选择实例':'Instance');
 $('explore').setAttribute('aria-label',zh?'产品演示':'Product demo');
 document.querySelector('meta[name="description"]').content=zh?'Rust 构建的自部署 MySQL 多实例监控，分析慢查询、长事务与锁等待。':'A self-hosted Rust monitor for MySQL slow queries, long transactions and lock waits. Investigate incidents across multiple instances.';
 plot();
}
$('lang').onclick=()=>{
 zh=!zh;translate();
 const url=new URL(location.href);
 if(zh)url.searchParams.set('lang','zh');else url.searchParams.delete('lang');
 try{history.replaceState(null,'',url)}catch{}
};
function menu(open){$('nav').classList.toggle('open',open);$('menu').setAttribute('aria-expanded',open)}
$('menu').onclick=()=>menu(!$('nav').classList.contains('open'));
$('nav').onclick=()=>menu(false);
document.addEventListener('keydown',e=>{if(e.key==='Escape'&&$('nav').classList.contains('open')){menu(false);$('menu').focus()}});
tabs.forEach((tab,i)=>tab.onclick=()=>{panel=i;plot()});
document.querySelectorAll('[data-panel]').forEach(el=>el.onclick=()=>{panel=Number(el.dataset.panel);plot()});
$('node').onchange=plot;
let timer;
$('copy').onclick=async()=>{
 try{
  await navigator.clipboard.writeText($('cmd').textContent);
  $('copy').textContent=zh?'已复制':'Copied';
 }catch{
  const range=document.createRange();range.selectNodeContents($('cmd'));
  const selection=getSelection();selection.removeAllRanges();selection.addRange(range);
  $('copy').textContent=zh?'已选中，请手动复制':'Selected · copy manually';
 }
 clearTimeout(timer);timer=setTimeout(()=>$('copy').textContent=zh?'复制命令':'Copy commands',2400);
};
translate();
