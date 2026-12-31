// Is a group hung up when its own stopped-and-killed members end, with the leader's parent still there?
#include <signal.h>
#include <stdio.h>
#include <unistd.h>
#include <sys/wait.h>
static volatile sig_atomic_t hups;
static void h(int s){ hups++; }
int main(int c,char**v){
  if(c>1){ if(fork()){int st;wait(&st);return 0;} setsid(); }
  int hit=0,n=400;
  for(int i=0;i<n;i++){
    pid_t l=fork();
    if(!l){ setpgid(0,0); signal(SIGHUP,h);
      int p[2]; pipe(p);
      pid_t s=fork();
      if(!s){ signal(SIGHUP,SIG_DFL); pid_t k[3]; for(int j=0;j<3;j++){ k[j]=fork(); if(!k[j]) for(;;) pause(); } write(p[1],k,sizeof k); for(;;) pause(); }
      pid_t k[3]; read(p[0],k,sizeof k);
      kill(s,SIGSTOP); for(int j=0;j<3;j++) kill(k[j],SIGSTOP);
      kill(s,SIGKILL); for(int j=0;j<3;j++) kill(k[j],SIGKILL);
      waitpid(s,0,0); usleep(20000); _exit(hups?1:0);
    }
    int st; waitpid(l,&st,0); if(!WIFEXITED(st)||WEXITSTATUS(st)) hit++;
  }
  printf("sid %d: hung up in %d of %d\n",(int)getsid(0),hit,n); return 0;
}
