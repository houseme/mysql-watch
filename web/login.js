'use strict';
const form=document.querySelector('form'),out=document.querySelector('output'),button=form.querySelector('button');
form.onsubmit=async e=>{
 e.preventDefault();button.disabled=true;out.textContent='';
 const password=document.getElementById('password');
 try{
 const res=await fetch('/api/login',{method:'POST',headers:{'X-MySQL-Watch':'local','Content-Type':'application/json'},body:JSON.stringify({username:document.getElementById('account').value,password:password.value})});
 if(res.ok){location.replace('/');return}
 out.textContent=res.status===429?'登录尝试过多，请稍后重试。':res.status===401?'账号或密码错误，或账号已停用。':'暂时无法登录，请检查服务。'
 }catch{out.textContent='网络异常，请稍后重试。'}finally{password.value='';button.disabled=false}
};
