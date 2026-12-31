// Does a group leader get SIGHUP when its parent exits while a member of its group is stopped?
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
static void h(int s){ char b[64]; int n=snprintf(b,64,"  pid %d (group %d) got signal %d\n",getpid(),getpgrp(),s); write(1,b,n);}
int main(int c,char**v){
  for(int stopped=0;stopped<2;stopped++){
    printf("member stopped: %d\n",stopped); fflush(stdout);
    pid_t mid=fork();
    if(!mid){ // the leader's parent
      pid_t r=fork();
      if(!r){ setpgid(0,0); signal(SIGHUP,h); signal(SIGCONT,h);
        pid_t k=fork(); if(!k){ pause(); _exit(0);} 
        if(stopped) kill(k,SIGSTOP);
        for(int i=0;i<10;i++) usleep(100000);
        kill(k,SIGKILL); waitpid(k,0,0); _exit(0);}
      usleep(300000); _exit(0);
    }
    waitpid(mid,0,0); sleep(1);
  }
}
