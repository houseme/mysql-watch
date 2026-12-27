'use strict';
const $=id=>document.getElementById(id);
const element=(tag,text,cls)=>{const el=document.createElement(tag);if(text!=null)el.textContent=text;if(cls)el.className=cls;return el};
const tabs=[...document.querySelectorAll('nav button')];
const dt=t=>t==null?'—':new Date(t*1000+28800000).toISOString().slice(5,19).replace('T',' ');
const ms=t=>t==null?'—':t>=1000?(t/1000).toFixed(2)+' s':t.toFixed(t>0&&t<0.1?3:1)+' ms';
let nodes=[],data=null,tab=0,filter='',request=0,detailId=0;
async function get(path){
 const r=await fetch('/api/'+path,{headers:{'X-MySQL-Watch':'local'},cache:'no-store',signal:AbortSignal.timeout(10000)});
 if(r.status===401)location.replace('/login');
 if(!r.ok)throw Error();return r.json()
}
function table(box,headers,rows,empty='所选时段暂无记录'){
 const area=element('div',null,'scroll'),t=element('table');area.append(t);box.append(area);
 const head=t.createTHead().insertRow();headers.forEach(h=>head.append(element('th',h)));
 const body=t.createTBody();
 for(const row of rows){const tr=body.insertRow();for(const value of row){const td=tr.insertCell();if(value instanceof Node)td.append(value);else{td.textContent=value??'—';if(String(value).length>30){td.title=String(value);td.className='wrap'}}}}
 if(!rows.length)area.append(element('div',empty,'empty'))
}
function lockGraph(section,relations){
 if(!relations.length)return;
 section.addEventListener('toggle',()=>{
  if(!section.open||section.querySelector('svg'))return;
  const svg=(tag,attrs,text)=>{
   const node=document.createElementNS('http://www.w3.org/2000/svg',tag);
   for(const [key,val] of Object.entries(attrs))node.setAttribute(key,val);
   if(text!=null)node.textContent=text;
   return node
  };
  const sample=relations.slice(0,32),height=sample.length*54+12;
  const graph=svg('svg',{viewBox:'0 0 720 '+height,width:720,height,role:'img','aria-label':'等待线程指向关联线程，实线表示直接证据，虚线表示候选或推断'});
  sample.forEach(([a,b,kind,obj],i)=>{
   const y=32+i*54,direct=kind.startsWith('L4'),color=direct?'#cd5547':'#988049';
   for(const [x,label] of [[84,a],[636,b]]){
    graph.append(svg('rect',{x:x-80,y:y-18,width:160,height:36,rx:8,stroke:color,fill:'none'}),svg('text',{x,y:y+4,'text-anchor':'middle',fill:'currentColor','font-size':12},label))
   }
   graph.append(svg('path',{d:'M164 '+y+' H550',stroke:color,'stroke-dasharray':direct?'none':'6 4'}),svg('path',{d:'M554 '+y+' l-10 -5 v10 Z',fill:color}));
   for(const [dy,label] of [[-6,kind],[16,obj.length>42?obj.slice(0,40)+'…':obj]])graph.append(svg('text',{x:360,y:y+dy,'text-anchor':'middle',fill:'currentColor','font-size':12},label))
  });
  const div=element('div',null,'scroll');div.append(graph);
  section.querySelector('summary').after(element('small','等待方 → 关联方 · 虚线仅表示候选或推断 · 图示 '+sample.length+'/'+relations.length+' 条，详见下表'),div)
 })
}
function card(title,value,caption){
 const c=element('div',null,'card');c.append(element('small',title),element('b',value??'—'),element('small',caption));$('cards').append(c)
}
function fleet(){
 const strip=$('fleet');strip.replaceChildren();
 for(const v of nodes){
  const h=v.health,selected=String(v.idx)===$('node').value;
  const b=btn('',()=>{$('node').value=v.idx;$('node').onchange()});
  b.setAttribute('aria-pressed',selected);
  b.append(element('i',null,'dot '+(!h?'':h.failed||h.open?'danger':h.fresh?'ok':'alert')),element('strong',v.instance),
    element('small',!h?'暂无状态':(h.open?'事故处理中':h.failed?'采集异常':h.fresh?'采集正常':'数据已过期')+' · 待发 '+h.alerts));
  strip.append(b);if(selected&&strip.scrollWidth>strip.clientWidth)strip.scrollLeft=b.offsetLeft-strip.offsetLeft
 }
 $('headline').textContent=$('node').selectedOptions[0]?.text||'实例概览';
}
function pulse(d){
 const box=$('pulse');box.replaceChildren();box.hidden=!d;box.style.display=d?'grid':'none';if(!d)return;
 const [ok,total]=d.coverage;
 const row=(label,value)=>{const el=element('div',null,'row');el.append(element('span',label),element('strong',value??'—'));box.append(el)};
 box.append(element('h2','采集与存储'));
 row('窗口覆盖率',total?(ok>0&&ok*1000<total?'<0.1':(100*ok/total).toFixed(1))+'% · '+ok+'/'+total:'—');
 const progress=element('progress');progress.max=total||1;progress.value=ok;progress.setAttribute('aria-label','采集覆盖率');box.append(progress);
 row('当前存储',d.backend+' · '+({Normal:'正常',Warning:'空间预警',Critical:'空间不足'}[d.disk]??'容量未知'));
 row('远端待写',d.backend==='Sqlite'?'仅本地':d.remote.items+' 条');
 row('最近写入 / 刷盘',ms(d.write_ms)+' / '+ms(d.flush_ms));
 row('累计跳轮 / 通知冷却',(d.skipped??0)+' 次 / '+(d.cooldown??0)+' 秒')
}
function summary(){
 fleet();pulse(data);
 const d=data;
 $('cards').replaceChildren();$('plot').replaceChildren();$('chart').hidden=!d?.logs;
 if(!d)return;
 const total=d.buckets.reduce((a,b)=>a+b,0);
 card('慢查询记录',d.logs?total:null,d.logs?'所选时间范围':'仅现场探测');
 card('最长耗时',ms(d.max),'平均 '+ms(d.avg));
 card('元数据锁等待',d.waiting,'活跃样本 '+(d.active??'—'));
 card('待发送通知',d.pending,d.blocked?'目标不匹配，暂停发送':'当前队列');
 const step=(d.end+1-d.start)/24,max=Math.max(...d.buckets,1);
 $('hint').textContent='每格 '+step/60+' 分钟 · 峰值 '+Math.max(...d.buckets)+' 条';
 const hint=$('hint').textContent;
 d.buckets.forEach((v,i)=>{
 const bar=element('div',null,v?'bar':'bar zero');
 bar.style.height=(v/max*86)+'%';bar.tabIndex=0;bar.title=dt(d.start+i*step)+' 起 · '+v+' 条';bar.setAttribute('aria-label',bar.title);
 bar.onfocus=bar.onmouseenter=()=>{$('hint').textContent=bar.title};
 bar.onblur=bar.onmouseleave=()=>{$('hint').textContent=hint};
 if(v)bar.append(element('span',v));$('plot').append(bar)
 });
 $('from').textContent=dt(d.start);$('to').textContent=dt(d.end)
}
async function reviews(box){
 const idx=$('node').value,area=element('div','读取中…');box.append(area);
 try{
 const rows=await get('reviews/'+idx);if(!area.isConnected)return;
 area.replaceChildren(element('small','最近 100 份已有模型结果 · 不会发起新的模型请求。费用按百万分之一货币单位录入。'));
 if(!rows.length)area.append(element('div','暂无模型建议。请先在授权环境使用 report --llm 生成。','empty'));
 for(const r of rows){
  const item=element('details'),grid=element('div',null,'fields'),form=element('form'),note=element('output',null,'notice');
  const labels={accepted:'采纳',rejected:'拒绝',uncertain:'待确认'};
  item.append(element('summary',r.period+' · '+r.model+' · '+(labels[r.decision]??'未复核')),element('small','采样 '+dt(r.source_start)+' 至 '+dt(r.source_end)+' · 生成 '+dt(r.generated)+' · 输入 / 输出 Token '+(r.input_tokens??'—')+' / '+(r.output_tokens??'—')),element('p',r.suggestion));
  const decision=field(grid,'复核结论','select',''),cost=field(grid,'费用（微单位）','number',r.cost_micros??'');
  for(const [key,text] of Object.entries(labels))decision.add(new Option(text,key));decision.value=r.decision??'uncertain';cost.min=0;cost.max=4294967295;cost.placeholder='留空保留已有费用';
  const save=element('button','保存复核','primary');form.append(grid,save,note);
  form.onsubmit=async ev=>{ev.preventDefault();save.disabled=true;
    try{await post('review/'+idx,{period:r.period,input_hash:r.input_hash,generated:r.generated,decision:decision.value,cost_micros:cost.value===''?null:Number(cost.value)});
      item.querySelector('summary').textContent=r.period+' · '+r.model+' · '+labels[decision.value];note.textContent='复核已保存';note.style.color='#08766c'
    }catch(err){note.textContent=err.message;note.style.color=''}finally{save.disabled=false}};
  item.append(form);area.append(item)
 }
 }catch{area.textContent='复核结果暂不可用，请检查权限和数据版本。'}
}
function render(){
 const box=$('panel');box.replaceChildren();tabs.forEach((b,i)=>b.setAttribute('aria-pressed',i===tab));
 if(tab===3){
 const status={disabled:'未开启',unavailable:'不可用',stale:'已过期',observed:'已观测'};
 table(box,['实例','集群','观测状态','只读标志','复制来源 / 接收状态','距今'],nodes.map(v=>[v.instance,v.cluster,status[v.status],v.read_only==null?'—':v.read_only?'是':'否',v.channels?.map(ch=>(ch.source??'未匹配')+' / '+ch.receiver+' · 应用 '+(ch.applier?.state??'未知')+' · 最近应用耗时 '+ms(ch.applier?.last_apply_us==null?null:ch.applier.last_apply_us/1000)+' · 接收错误 '+(ch.receiver_error??'未知')+' · 应用错误 '+(ch.applier?.worker_error??'未知')+' · 剩余延迟 '+(ch.applier?.remaining_delay_s==null?'未知':ch.applier.remaining_delay_s+' 秒')).join('，')||'—',v.age_seconds==null?'—':v.age_seconds+' s']));
 box.append(element('small','拓扑仅展示当前账号可见的实例。只读标志不能证明主从关系，接收线程运行不代表数据已追平。'));return
 }
 if(!data){box.append(element('div','尚无可用采集数据，请核对实例和采集服务。','empty'));return}
 if(tab===6){reviews(box);return}
 if(tab===5){
 const remote=data.remote||{};box.append(element('h2','远端持久化'));
 table(box,['待写','字节','最老积压（秒）','上次成功','故障类别','回填进度'],[[remote.items,remote.bytes,remote.oldest_seconds,remote.success?dt(Number(remote.success)):'—',remote.error,remote.backfill]]);
 box.append(element('h2','采集缺口与重试'),element('small','已覆盖时段 '+data.coverage[0]+' / '+data.coverage[1]+' · 最近 100 条记录'));
 table(box,['首次观察','原因','尝试次数','解决时间'],data.gaps.map(g=>[dt(g.started),g.reason,g.attempts,dt(g.closed)]));
 box.append(element('h2','调度延迟'),element('small','最近 100 次跳轮，按相邻启动时间估算。时钟变化也会产生记录。'));
 table(box,['上次','本次','任务','周期（秒）','跳过轮数'],data.delays.map(d=>[dt(d.previous),dt(d.time),d.source==='probe'?'探测':'慢日志',d.period,d.missed]));return
 }
 if(tab===4){
 box.append(element('small','最近 48 份已保存的本地分析 · 独立于上方时间范围'));
 if(!data.reports.length)box.append(element('div','尚未生成分析报告','empty'));
 data.reports.forEach(([period,notes],idx)=>{const item=element('details');item.open=idx===0;
 item.append(element('summary',period.length===10?period+' 日报':period.slice(0,10)+' '+period.slice(11)+':00 小时报'),element('p',notes));box.append(item)});return
 }
 if(tab===0){
 const row=element('div',null,'row'),input=element('input'),results=element('div');
 input.type='search';input.id='search';input.placeholder='筛选过程名、操作或指纹';input.value=filter;
 const count=element('small'),sort=element('select'),paging=element('div',null,'pager'),note=element('output',null,'notice');
 sort.add(new Option('最新优先','time'));sort.add(new Option('耗时最高','ms'));sort.add(new Option('扫描最多','rows'));sort.setAttribute('aria-label','已加载记录排序');
 input.setAttribute('aria-label','筛选已加载记录');row.append(count,sort,input);box.append(row,results,paging,note);
 const d=data,idx=$('node').value,total=d.buckets.reduce((a,b)=>a+b,0);
 const fill=()=>{filter=input.value;results.replaceChildren();
 const visible=d.slow.filter(r=>r[2].toLowerCase().includes(filter.trim().toLowerCase()));
 if(sort.value!=='time'){const col=sort.value==='ms'?1:3;visible.sort((a,b)=>(b[col]??-1)-(a[col]??-1))}
 count.textContent='已加载 '+d.slow.length+' / '+total+' 条 · 匹配 '+visible.length+' 条';
 table(results,['时间','操作 / 过程 / 指纹','耗时','扫描行数','锁耗时'],visible.map(r=>[dt(r[0]),r[2],element('span',ms(r[1]),'pill'),r[3],ms(r[4])]),!d.logs?'此实例仅进行现场探测，未配置慢日志。':filter?'已加载的记录中没有匹配项':'所选时段未收录慢查询')};
 const more=btn('加载更早 100 条',async()=>{
   const last=d.slow.at(-1);more.disabled=true;note.textContent='';
   try{const entries=await get(['slow',idx,d.start,d.end,last[0],last[5]].join('/'));
     if(data!==d||!paging.isConnected)return;
     d.slow.push(...entries);fill();more.hidden=entries.length<100||d.slow.length>=total
   }catch{note.textContent='加载失败，请重试。'}finally{more.disabled=false}
 });
 if(d.slow.length&&d.slow.length<total)paging.append(more);
 sort.onchange=input.oninput=fill;fill()
 }else if(tab===1){
 if(data.waiting==null){box.append(element('div',data.probes?'现场样本过期或探测不可用':'此实例没有启用实时探测','empty'));return}
 box.append(element('small','最近现场 '+dt(data.probe_time)+' · 独立于上方时间范围'+(data.incomplete?' · 样本不完整':'')));
 table(box,['库名','表名','等待线程','最长状态','重点对象'],(data.tables??[]).map(v=>[v.schema,v.table,v.waiters,v.seconds+' s',v.priority?'是':'否']),data.waiting?'等待对象尚未确认':'本轮未观察到 MDL 等待');
 box.append(element('h2','InnoDB 数据锁'));table(box,['等待线程','阻塞线程'],(data.edges??[]).map(v=>[v[0],v[1]]),data.edges?'未观察到等待关系':'本轮未采集详细锁关系')
 }else{
 box.append(element('small','与所选时间相交的最近 50 起事故'));
 const jump=element('input');jump.placeholder='粘贴 MW- 消息或事故编号';box.append(jump,btn('打开事故',()=>{if(/^MW-[0-9-]{1,90}$/.test(jump.value.trim()))detail(jump.value.trim());else{jump.setCustomValidity('请填写 MW- 开头的消息或事故编号');jump.reportValidity();jump.oninput=()=>jump.setCustomValidity('')}}));
 table(box,['事件编号','开始','结束','归档','详情'],data.incidents.map(r=>{const b=element('button','查看时间线');b.onclick=()=>detail(r[0]);return [r[0],dt(r[1]),dt(r[2]),r[3]?'待导出':'已导出',b]}))
 }
}
async function detail(id,before){
 const seq=++detailId,box=$('detail');$('title').textContent=id;box.textContent='加载中…';if(!$('modal').open)$('modal').showModal();
 try{
 const rows=await get('frames/'+$('node').value+'/'+encodeURIComponent(id)+(before?'/'+before:''));if(seq!==detailId)return;
 if(!rows.length){box.textContent=before?'已到最早记录':'当前实例没有对应事故，或该消息未关联事故。';return}
 id=rows[0].incident??id;$('title').textContent=id;
 box.replaceChildren(element('p','最近 100 帧，按时间倒序。候选线程仅供排查，不代表已确认根因。'));
 const phases={draining:'活跃请求消化中',drained:'活跃请求已清空',observing:'恢复观察中',mdl_cleared:'MDL 等待已清空'};
 table(box,['时间','事件','活跃','MDL 等待','最长状态','候选线程','数据锁边'],rows.map(r=>[dt(r.at),(r.lost?'失去可见性':r.recovered?'已恢复':r.batch?'慢日志 × '+r.statements:(r.mdl_cleared&&r.phase==='draining'?'MDL 等待已清空 · ':'')+(phases[r.phase]??r.severity??'采样'))+(r.incomplete?' · 不完整':''),r.active,r.waiting,r.longest==null?null:r.longest+' s',r.roots?.map(x=>x.thread).join(', ')||'—',r.edges?.map(x=>x.join(' → ')).join(', ')||'—']))
 if(rows[0]?.delivery?.length){box.append(element('h2','告警送达'));table(box,['消息编号','入队','平台确认','失败次数'],rows[0].delivery.map(d=>['MW-'+d.id,dt(d.queued),dt(d.confirmed),d.retries]))}
 if(rows.length===100)box.append(btn('更早 100 帧',()=>detail(id,rows.at(-1).seq)));
 const url=new URL(location.href);url.hash=new URLSearchParams({instance:$('node').selectedOptions[0].text,incident:id});const link=element('a','事故直达链接');link.href=url.href;box.append(link);
 for(const r of rows.filter(v=>v.graph||v.incomplete)){
 const section=element('details');const edges=r.graph||{};
 section.append(element('summary',dt(r.at)+' · 等待关系与证据'+(r.incomplete?'（不完整）':'')),element('small','连接代次 '+(r.generation?.slice(0,10)??'未知')+' · 历史 '+(r.history_status??'未采集')));
 if(r.history_context){const c=r.history_context;section.append(element('p','历史线程 '+c.thread+' · 同帧连接 '+(c.connection??'无法确认')+' · 节点 '+(c.node?.slice(0,10)??'未知')))}
 const reasons=[r.generation_changed?'连接或节点已切换':'',r.query_failed?'证据查询失败':'',r.truncated?'样本超限截断':'',r.transaction_status?'事务 '+r.transaction_status:''].filter(Boolean);
 if(reasons.length)section.append(element('p',reasons.join(' · ')));
 const relations=[...(edges.data_edges??r.edges??[]).map(([a,b])=>[a,b,'L4 引擎直接证据','—']),...(edges.mdl_candidates??[]).map(x=>[x.waiter,x.holder,'L3 候选冲突',x.schema+'.'+x.table]),...(edges.queue_hypotheses??[]).map(x=>[x.waiter,x.prior_request,'排队推断',x.schema+'.'+x.table])];
 lockGraph(section,relations);
 table(section,['等待 → 相关线程','证据','对象'],relations.map(([a,b,k,t])=>[a+' → '+b,k,t]));box.append(section)
 }
 }catch{if(seq===detailId)box.textContent='时间线暂不可用，请稍后重试'}
}
async function load(){
 const seq=++request;const sel=$('node');let n=sel.value,listed=false;
 try{
 const list=await get('nodes');if(seq!==request)return;nodes=list;listed=true;
 if(!list.length){$('settings').disabled=true;sel.replaceChildren();data=null;summary();render();$('status').textContent='当前账号尚未获授权，请联系管理员分配实例。';return}
 $('settings').disabled=false;sel.replaceChildren(...list.map(v=>new Option(v.instance,v.idx)));if(list.some(v=>String(v.idx)===n))sel.value=n;n=sel.value;
 const deep=new URLSearchParams(location.hash.slice(1));if(deep.has('instance')){const node=list.find(v=>v.instance===deep.get('instance'));if(node){sel.value=node.idx;n=sel.value}}
 const daily=$('range').value==='day';
 if(daily&&!$('date').value)$('date').value=$('date').max;
 const d=await get(daily?'day/'+n+'/'+$('date').value:'view/'+n+'/'+$('range').value);if(seq!==request)return;
 data=d;if(deep.has('incident')&&deep.get('instance')===list.find(v=>String(v.idx)===n).instance){history.replaceState(null,'',location.pathname);detail(deep.get('incident'))}const open=nodes.find(v=>String(v.idx)===n)?.health?.open;
 const warn=open||!d.current||d.blocked||d.incomplete||d.remote.error;
 $('status').className=warn?'warn':'';
 $('status').textContent=(d.current?'采集数据近期已更新':'历史视图 · 请检查采集服务')+'　最近采集 '+dt(d.last)+(open?'　有未结束事故，请查看时间线':'')+(daily?'　历史窗口 '+$('date').value+' · 锁与队列为当前状态':'')+(d.remote.error?'　存储异常':'')+(d.blocked?'　通知暂停':'')+(d.incomplete?'　现场样本不完整':'')
 }catch{if(seq!==request)return;if(!listed){nodes=[];sel.replaceChildren();$('settings').disabled=true}data=null;$('status').className='fail';$('status').textContent='无法读取本地状态库，请先完成采集或检查实例配置。'}
 summary();render()
}
tabs.forEach((b,i)=>b.onclick=()=>{tab=i;render()});$('close').onclick=()=>$('modal').close();
$('date').max=$('date').value=new Date(Date.now()-16*3600000).toISOString().slice(0,10);
$('date').onchange=$('node').onchange=$('range').onchange=()=>{$('date').hidden=$('range').value!=='day';filter='';data=null;summary();render();load()};
$('refresh').onclick=load;setInterval(()=>{if($('auto').checked&&!document.hidden&&!$('modal').open&&tab!==6&&$('date').hidden&&document.activeElement?.id!=='search'&&!(tab===0&&data?.slow?.length>100))load()},30000);

const roles={admin:'管理员',operator:'运维员',viewer:'查看员'};
async function post(path,data){
 const r=await fetch('/api/'+path,{method:'POST',headers:{'X-MySQL-Watch':'local','Content-Type':'application/json'},body:JSON.stringify(data)});
 if(r.status===401)location.replace('/login');
 if(!r.ok)throw Error(({403:'没有操作权限',409:'内容或权限已变化，请刷新后确认最新版本。',429:'操作频繁，请稍后重试。'})[r.status]||'保存失败，请检查字段、密码长度及阈值顺序。');
 return r.json()
}
function modal(title){
 $('title').textContent=title;const box=$('detail');box.replaceChildren();if(!$('modal').open)$('modal').showModal();return box
}
function btn(text,action,primary=false){
 const b=element('button',text,primary?'primary':'');b.type='button';b.onclick=action;return b
}
function field(box,title,type,value){
 const label=element('label',title);const input=element(type==='select'?'select':'input');
 if(type!=='select')input.type=type;
 if(type==='checkbox')input.checked=value;else input.value=value;
 label.append(input);box.append(label);return input
}
$('logout').onclick=async()=>{try{await post('logout',{});location.replace('/login')}catch{alert('退出失败，请重试。')}};
$('settings').onclick=async()=>{
 const idx=$('node').value;
 if(!idx||!nodes.some(v=>String(v.idx)===idx))return;
 const box=modal('在线配置 · '+nodes.find(v=>String(v.idx)===idx).instance);
 const seq=++detailId;
 try{
 const s=await get('settings/'+idx);if(seq!==detailId)return;
 box.append(element('small','版本 '+s.revision+' · '+(s.overridden?'在线覆盖':'文件默认值')+'。保存后由运行中的采集服务自动读取，不修改原配置文件。'));
 if(s.applied)box.append(element('small','采集器最近读取 v'+s.applied.revision+' · '+dt(s.applied.time)));
 const form=element('form'),grid=element('div',null,'fields'),note=element('output',null,'notice');
 const limits={collection_seconds:['慢日志周期（秒）',30,3600],probe_seconds:['探测周期（秒）',10,300],cooldown_seconds:['告警冷却（秒）',0,3600],slow_ms:['慢查询（毫秒）',1,86400000],warning_ms:['预警（毫秒）',1,86400000],critical_ms:['严重（毫秒）',1,86400000],emergency_ms:['紧急（毫秒）',1,86400000]};
 const inputs={};
 for(const [k,[label,min,max]] of Object.entries(limits)){
 const i=field(grid,label,'number',s.values[k]);Object.assign(i,{min,max,required:true});inputs[k]=i}
 const buttons=element('div',null,'tools');
 async function apply(reset){
 if(!reset&&!form.reportValidity())return;
 if(reset&&!confirm('恢复此实例的文件默认值？'))return;
 const values=reset?null:Object.fromEntries(Object.entries(inputs).map(([k,i])=>[k,i.valueAsNumber]));
 try{const v=await post('settings/'+idx,{revision:s.revision,values});
 box.replaceChildren(element('h2','已保存 · 版本 '+v.revision),element('p','采集服务将在后续调度时读取新设置。'))}catch(e){note.textContent=e.message}
 }
 buttons.append(btn('保存配置',()=>apply(false),true),btn('恢复文件默认值',()=>apply(true)));
 for(const [k,i] of Object.entries(inputs)){if(s.values[k]!==s.defaults[k])i.parentNode.append(element('small','文件值 '+s.defaults[k]))}
 for(const item of s.history){
 const prev=item.previous?JSON.parse(item.previous):s.defaults;
 const cur=item.body?JSON.parse(item.body):s.defaults;
 const changes=Object.keys(cur).filter(k=>cur[k]!==prev[k]).map(k=>limits[k][0]+': '+prev[k]+' → '+cur[k]);
 const row=element('div',null,'row');row.append(element('small','v'+item.version+' · '+dt(item.time)+' · '+item.actor+' · '+changes.join(' / ')));
 row.append(btn('恢复此变更前的值',async()=>{if(!confirm('确定创建新的恢复版本？'))return;try{await post('settings/'+idx,{revision:s.revision,values:item.previous?prev:null});$('settings').click()}catch(e){note.textContent=e.message}}));box.append(row)
 }
 form.append(grid,element('small','耗时阈值必须严格递增。各周期只对已启用的数据源生效。'),buttons,note);
 form.onsubmit=e=>{e.preventDefault();apply(false)};box.prepend(form)
 }catch{box.textContent='配置暂不可用'}
};
$('users').onclick=async()=>{
 const box=modal('账号管理'),seq=++detailId;
 try{
 const data=await get('users');if(seq!==detailId)return;
 const editor=element('form');
 function edit(u){
 editor.replaceChildren();editor.append(element('b',u?'编辑账号':'创建账号'));
 const grid=element('div',null,'fields'),name=field(grid,'账号','text',u?.name||''),role=field(grid,'角色','select',''),pw=field(grid,u?'新密码（留空不变）':'密码（至少 12 位）','password',''),enabled=field(grid,'允许登录','checkbox',u?.enabled??true);
 for(const k in roles)role.add(new Option(roles[k],k));role.value=u?.role||'viewer';
 name.autocomplete='username';name.readOnly=!!u;name.required=true;name.pattern='[a-zA-Z0-9_.\\-]{3,48}';pw.autocomplete='new-password';pw.required=!u;pw.minLength=12;
 const note=element('output',null,'notice'),save=element('button',u?'保存并注销该用户会话':'创建账号','primary');
 const scope=element('div',null,'tools');const boxes=data.instances.map(n=>field(scope,n,'checkbox',u?.instances?.includes(n)??false));role.onchange=()=>{scope.style.display=role.value==='admin'?'none':'flex'};role.onchange();
 editor.append(grid,scope,element('small','账号限 3–48 位英文、数字、点、下划线或连字符。管理员可查看全部实例，其余角色仅可查看勾选项。'),save,note);
 editor.onsubmit=async e=>{e.preventDefault();save.disabled=true;
 try{const r=await post('users',{instances:data.instances.filter((_,i)=>boxes[i].checked),username:name.value,role:role.value,enabled:enabled.checked,password:pw.value||null,create:!u});
 if(r.reauth)location.replace('/login');else $('users').click()}catch(e){note.textContent=e.message}finally{pw.value='';save.disabled=false}}
 }
 box.append(editor);edit();
 const head=element('div',null,'row');head.append(element('h2','用户列表'),btn('新增',()=>edit()));box.append(head);
 table(box,['账号','角色','状态','操作'],data.users.map(u=>[u.name,roles[u.role],u.enabled?'启用':'停用',btn('编辑',()=>{edit(u);editor.scrollIntoView()})]));
 box.append(element('h2','最近操作'));
 const actions={initialize:'初始化',reset:'本机重置',login:'登录',logout:'退出',login_failed:'登录失败',create:'新增',update:'修改',disable:'停用',reset_password:'重置密码',settings:'保存配置',restore:'恢复配置'};
 table(box,['时间','操作者','动作','对象'],data.audit.map(([t,a,k,v])=>[dt(t),a,actions[k]||k,v]));
 }catch{box.textContent='用户列表暂不可用'}
};
function identify(){
 get('me').then(p=>{
 $('identity').textContent=p.name+' · '+roles[p.role];
 $('reviewTab').hidden=p.role==='viewer';$('users').hidden=p.role!=='admin';$('settings').hidden=p.role==='viewer';
 setTimeout(()=>location.replace('/login'),Math.max(0,p.expires*1000-Date.now()));load()
 }).catch(()=>location.replace('/login'))
}
window.addEventListener('pageshow',event=>{if(event.persisted)location.reload()});
identify();
